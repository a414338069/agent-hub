mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_hub::{
    CleanupReport, GateEvidence, GitOpsError, GitPhaseEngine, Initiative, LocalGitEngine,
    MergeCompletion, PreparedWorktree, WorkPackage,
};
use reqwest::StatusCode;
use serde_json::json;
use support::*;
use tokio::time::{sleep, timeout};

#[cfg(windows)]
const SLOW_VERIFY_CMD: &str = "ping -n 3 127.0.0.1 >NUL";
#[cfg(not(windows))]
const SLOW_VERIFY_CMD: &str = "sleep 2";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_verify_cmd_does_not_block_status_or_global_pause() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = server.http.clone();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [{
                    "code": "SLOW-VERIFY",
                    "title": "Long-running mechanical gate",
                    "verify_cmd": SLOW_VERIFY_CMD,
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let package = packages[0].clone();
    let work_package_id = package["id"].as_i64().unwrap();
    let _claimed = claim_and_commit(&http, &repo, &package).await;

    let submit_started = Instant::now();
    let submit_http = http.clone();
    let submit_task = tokio::spawn(async move {
        submit_http
            .post(
                &format!("/api/work-packages/{work_package_id}/submit"),
                Some(json!({"summary": "run the slow verification"})),
            )
            .await
    });
    sleep(Duration::from_millis(250)).await;
    assert!(
        !submit_task.is_finished(),
        "verify_cmd should still be running while the following requests are probed"
    );

    let status_started = Instant::now();
    let (status, status_body) = timeout(Duration::from_millis(300), http.get("/api/status"))
        .await
        .expect("GET /api/status must not be blocked by the running verify_cmd");
    assert_eq!(status, StatusCode::OK, "{status_body}");
    assert!(status_started.elapsed() < Duration::from_millis(300));
    assert_eq!(status_body["work_packages"]["by_status"]["IN_DEV"], 1);

    let pause_started = Instant::now();
    let (status, pause_body) = timeout(
        Duration::from_millis(300),
        http.post("/api/control/pause", None),
    )
    .await
    .expect("POST /api/control/pause must not be blocked by the running verify_cmd");
    assert_eq!(status, StatusCode::OK, "{pause_body}");
    assert_eq!(pause_body["globally_paused"], true);
    assert!(pause_started.elapsed() < Duration::from_millis(300));
    let (_, paused_status) = http.get("/api/status").await;
    assert_eq!(paused_status["globally_paused"], true);
    assert_eq!(paused_status["initiatives"]["paused"], 1);

    let (submit_status, submit_body) = timeout(Duration::from_secs(6), submit_task)
        .await
        .expect("submit task should finish after the slow verify_cmd")
        .expect("join submit task");
    assert_eq!(
        submit_status,
        StatusCode::CONFLICT,
        "a gate result completed after global pause must not be committed: {submit_body}"
    );
    assert_eq!(submit_body["error"]["code"], "conflict");
    assert!(
        submit_started.elapsed() >= Duration::from_millis(800),
        "verify_cmd should have taken at least about one second"
    );

    let (status, package_after) = http
        .get(&format!("/api/work-packages/{work_package_id}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{package_after}");
    assert_eq!(package_after["status"], "IN_DEV");
    assert!(package_after["worktree_path"].is_string());
    let (_, timeline) = http
        .get(&format!("/api/work-packages/{work_package_id}/timeline"))
        .await;
    let committed_gate_event = timeline
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["event_type"] == "gate_passed");
    assert!(
        !committed_gate_event,
        "an uncommitted gate result must not leak into the timeline: {timeline}"
    );

    let (status, resumed) = http.post("/api/control/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["globally_paused"], false);
    let (_, package_resumed) = http
        .get(&format!("/api/work-packages/{work_package_id}"))
        .await;
    assert_eq!(package_resumed["status"], "IN_DEV");
    assert_eq!(
        package_resumed["worktree_path"],
        package_after["worktree_path"]
    );
}

struct FlakyMergeEngine {
    inner: LocalGitEngine,
    fail_merge_once: AtomicBool,
}

impl GitPhaseEngine for FlakyMergeEngine {
    fn prepare_claim(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<PreparedWorktree, GitOpsError> {
        self.inner.prepare_claim(initiative, package)
    }

    fn run_gate_phase(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
        prepared: &PreparedWorktree,
    ) -> Result<GateEvidence, GitOpsError> {
        self.inner.run_gate_phase(initiative, package, prepared)
    }

    fn merge_into_integration(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<MergeCompletion, GitOpsError> {
        if self.fail_merge_once.swap(false, Ordering::SeqCst) {
            return Err(GitOpsError::Serialization(
                "simulated transient merge failure".into(),
            ));
        }
        self.inner.merge_into_integration(initiative, package)
    }

    fn cleanup_prepared(
        &self,
        initiative: &Initiative,
        prepared: &PreparedWorktree,
    ) -> Result<CleanupReport, GitOpsError> {
        self.inner.cleanup_prepared(initiative, prepared)
    }

    fn cleanup_binding(
        &self,
        initiative: &Initiative,
        worktree_path: &str,
        branch_name: &str,
    ) -> Result<CleanupReport, GitOpsError> {
        self.inner
            .cleanup_binding(initiative, worktree_path, branch_name)
    }

    fn cleanup_all(&self, initiative: &Initiative) -> Result<CleanupReport, GitOpsError> {
        self.inner.cleanup_all(initiative)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_approval_retries_a_pending_merging_package_after_transient_git_failure() {
    let repo = GitRepo::new();
    let worktree_temp = tempfile::tempdir().expect("merge retry worktree temp");
    let engine = FlakyMergeEngine {
        inner: LocalGitEngine::new(worktree_temp.path().join("worktrees")),
        fail_merge_once: AtomicBool::new(true),
    };
    let server = TestServer::start_with_git(Arc::new(engine)).await;
    let http = server.http.clone();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(&http, initiative_id, "RETRY-MERGE").await;
    let package_id = package["id"].as_i64().unwrap();
    let _ = claim_and_commit(&http, &repo, &package).await;
    let submitted = submit_for_review(&http, package_id).await;
    assert_eq!(submitted["status"], "IN_REVIEW");

    let (status, failed_merge) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "looks good"})),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{failed_merge}");
    assert_eq!(failed_merge["error"]["code"], "git_error");
    let (_, pending) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(pending["status"], "MERGING");

    let (status, retried) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "retry merge"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{retried}");
    assert_eq!(retried["status"], "DONE");
    assert_eq!(retried["merge"]["outcome"], "merged");
    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "COMPLETED");
}
