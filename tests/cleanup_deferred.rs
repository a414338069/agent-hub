mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agent_hub::server::SharedGitEngine;
use agent_hub::{
    CleanupReport, GateEvidence, GitOpsError, GitPhaseEngine, Initiative, LocalGitEngine,
    MergeCompletion, PreparedWorktree, WorkPackage,
};
use reqwest::StatusCode;
use serde_json::json;
use support::*;

struct FailCleanupOnceEngine {
    inner: LocalGitEngine,
    fail_next_cleanup_binding: AtomicBool,
    cleanup_binding_calls: AtomicUsize,
}

impl GitPhaseEngine for FailCleanupOnceEngine {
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
        self.cleanup_binding_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_next_cleanup_binding.swap(false, Ordering::SeqCst) {
            return Err(GitOpsError::Cleanup {
                errors: vec![
                    "failed to remove worktree directory: os error 32 (The process cannot access the file because it is being used by another process.)"
                        .to_owned(),
                ],
            });
        }
        self.inner
            .cleanup_binding(initiative, worktree_path, branch_name)
    }

    fn cleanup_all(&self, initiative: &Initiative) -> Result<CleanupReport, GitOpsError> {
        self.inner.cleanup_all(initiative)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_review_keeps_merged_200_when_cleanup_fails_and_fallback_cleans_up() {
    let repo = GitRepo::new();
    let worktree_temp = tempfile::tempdir().expect("worktree temp");
    let engine = Arc::new(FailCleanupOnceEngine {
        inner: LocalGitEngine::new(worktree_temp.path().join("worktrees")),
        fail_next_cleanup_binding: AtomicBool::new(true),
        cleanup_binding_calls: AtomicUsize::new(0),
    });
    let shared: SharedGitEngine = engine.clone();
    let server = TestServer::start_with_git(shared).await;
    let http = server.http.clone();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(&http, initiative_id, "CLEANUP-DEFER").await;
    let package_id = package["id"].as_i64().unwrap();
    let claimed = claim_and_commit(&http, &repo, &package).await;
    let submitted = submit_for_review(&http, package_id).await;
    assert_eq!(submitted["status"], "IN_REVIEW");

    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "LGTM"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "cleanup failure after a successful merge must stay HTTP 200: {approved}"
    );
    assert_eq!(approved["status"], "DONE");
    assert_eq!(approved["action"], "approved");
    assert_eq!(approved["merge"]["outcome"], "merged");
    assert!(approved["decision"].is_null());
    assert!(approved["architect_review_count"].is_number());
    assert!(approved["architect_rotate_hint"].is_boolean());
    let warning = approved["cleanup_warning"]
        .as_str()
        .expect("cleanup_warning must be present when cleanup is deferred");
    assert!(warning.contains("cleanup"), "{warning}");
    assert!(warning.contains("os error 32"), "{warning}");
    let worktree = approved["worktree_path"]
        .as_str()
        .expect("worktree binding must be retained after cleanup failure");
    let branch = approved["branch_name"]
        .as_str()
        .expect("branch binding must be retained after cleanup failure");
    assert_eq!(worktree, claimed["worktree_path"].as_str().unwrap());
    assert_eq!(branch, claimed["branch_name"].as_str().unwrap());
    assert_eq!(engine.cleanup_binding_calls.load(Ordering::SeqCst), 1);
    assert!(
        std::path::Path::new(worktree).exists(),
        "failed cleanup must leave the worktree on disk for the fallback retry"
    );
    let branches_after_fail = repo.git(&repo.repo, &["branch", "--format=%(refname:short)"]);
    assert!(
        branches_after_fail
            .lines()
            .any(|item| item.trim() == branch),
        "failed cleanup must keep the temporary branch on disk: {branches_after_fail}"
    );

    let (status, stored) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored["status"], "DONE");
    assert_eq!(stored["worktree_path"], worktree);
    assert_eq!(stored["branch_name"], branch);

    let (status, timeline) = http
        .get(&format!("/api/work-packages/{package_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK, "{timeline}");
    let events = timeline.as_array().expect("timeline array");
    let deferred = events
        .iter()
        .find(|event| event["event_type"] == "cleanup_deferred")
        .expect("cleanup_deferred warning event");
    assert_eq!(deferred["actor"], "system");
    assert_eq!(deferred["work_package_id"], json!(package_id));
    assert_eq!(deferred["payload"]["worktree_path"], worktree);
    assert_eq!(deferred["payload"]["branch_name"], branch);
    assert_eq!(deferred["payload"]["binding_retained"], true);
    assert_eq!(deferred["payload"]["merge_outcome"], "merged");
    assert!(
        deferred["payload"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("os error 32")),
        "{deferred}"
    );
    assert!(
        deferred["payload"]["warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("deferred")),
        "{deferred}"
    );
    let merged_index = events
        .iter()
        .position(|event| event["event_type"] == "merge_succeeded")
        .expect("merge_succeeded event");
    let deferred_index = events
        .iter()
        .position(|event| event["event_type"] == "cleanup_deferred")
        .expect("cleanup_deferred event");
    assert!(
        merged_index < deferred_index,
        "cleanup_deferred must be recorded after merge_succeeded"
    );

    // A later package whose cleanup succeeds keeps the old response shape:
    // no cleanup_warning field and no cleanup_deferred event.
    let package_ok = add_work_package(&http, initiative_id, "CLEANUP-OK").await;
    let package_ok_id = package_ok["id"].as_i64().unwrap();
    let _claimed_ok = claim_and_commit(&http, &repo, &package_ok).await;
    let _submitted_ok = submit_for_review(&http, package_ok_id).await;
    let (status, approved_ok) = http
        .post(
            &format!("/api/work-packages/{package_ok_id}/review"),
            Some(json!({"decision": "approve", "comment": "LGTM"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved_ok}");
    assert_eq!(approved_ok["status"], "DONE");
    assert_eq!(approved_ok["merge"]["outcome"], "merged");
    assert!(
        approved_ok.get("cleanup_warning").is_none(),
        "optional cleanup_warning must be omitted on success: {approved_ok}"
    );
    assert_eq!(engine.cleanup_binding_calls.load(Ordering::SeqCst), 2);
    let (_, timeline_ok) = http
        .get(&format!("/api/work-packages/{package_ok_id}/timeline"))
        .await;
    assert!(
        !timeline_ok
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event_type"] == "cleanup_deferred")
    );

    // Fallback cleanup: completing the initiative retries cleanup and clears
    // the retained binding of the deferred package.
    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fallback completion must clean the retained binding: {completed}"
    );
    assert_eq!(completed["status"], "COMPLETED");
    let (status, cleared) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert!(
        cleared["worktree_path"].is_null(),
        "fallback cleanup must clear the worktree binding: {cleared}"
    );
    assert!(
        cleared["branch_name"].is_null(),
        "fallback cleanup must clear the branch binding: {cleared}"
    );
    assert!(
        !std::path::Path::new(worktree).exists(),
        "fallback cleanup must remove the leftover worktree directory"
    );
    let branches_after = repo.git(&repo.repo, &["branch", "--format=%(refname:short)"]);
    assert!(
        !branches_after.lines().any(|item| item.trim() == branch),
        "fallback cleanup must remove the temporary branch: {branches_after}"
    );
}
