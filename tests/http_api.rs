mod support;

use std::path::Path;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use support::*;
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_lifecycle_wires_real_git_sessions_handoffs_and_completion() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;

    let (status, empty) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["globally_paused"], false);
    assert_eq!(empty["initiatives"]["total"], 0);
    assert_eq!(empty["sse_subscribers"], 0);
    assert!(empty["latest_event_id"].is_null());

    let repo_path = repo.repo.to_string_lossy().into_owned();
    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-HTTP",
                "title": "HTTP lifecycle",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# HTTP lifecycle blueprint\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{initiative}");
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let integration_branch = initiative["integration_branch"]
        .as_str()
        .expect("integration branch");
    assert_eq!(initiative["status"], "ACTIVE");
    assert_eq!(initiative["blueprint_locked"], false);
    assert_eq!(integration_branch, "hub/REQ-HTTP");

    let (status, initiatives) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initiatives.as_array().unwrap().len(), 1);
    let (status, fetched) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["code"], "REQ-HTTP");

    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [{
                    "code": "WP-HTTP",
                    "title": "HTTP lifecycle package",
                    "description": "Exercise HTTP, SSE-relevant events, and real Git",
                    "scope": "agent-hub/src",
                    "non_goals": "web board",
                    "depends_on": [],
                }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let work_package_id = packages[0]["id"].as_i64().expect("work package id");
    assert_eq!(packages[0]["status"], "DRAFT");
    let (status, nested) = http
        .get(&format!("/api/initiatives/{initiative_id}/work-packages"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(nested.as_array().unwrap().len(), 1);
    let (status, package) = http
        .get(&format!("/api/work-packages/{work_package_id}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(package["status"], "DRAFT");

    let (status, locked) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/lock-blueprint"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{locked}");
    assert_eq!(locked["blueprint_locked"], true);
    let (_, ready) = http
        .get(&format!("/api/work-packages/{work_package_id}"))
        .await;
    assert_eq!(ready["status"], "READY_FOR_DEV");

    let (status, claimed) = http
        .post(&format!("/api/work-packages/{work_package_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["status"], "IN_DEV");
    assert!(
        claimed["claimed_harness"].is_null(),
        "empty claim body keeps claimed_harness NULL: {claimed}"
    );
    assert!(
        claimed["branch_name"]
            .as_str()
            .unwrap()
            .starts_with("hub-wp/")
    );
    let worktree = claimed["worktree_path"].as_str().expect("worktree path");

    let (status, session) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/sessions"),
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "sess-1",
                "seat": "lead",
                "token_used": 100,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    assert_eq!(session["seq"], 1);
    assert_eq!(session["status"], "ACTIVE");
    assert_eq!(session["token_used"], 100);
    let (status, usage) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/sessions"),
            Some(json!({"session_id": "sess-1", "token_used": 500})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["token_used"], 500);

    let (status, missing_handoff) = http
        .get(&format!(
            "/api/work-packages/{work_package_id}/handoffs/latest"
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing_handoff["error"]["code"], "not_found");
    let (status, heartbeat) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/heartbeat"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{heartbeat}");
    assert_eq!(heartbeat["status"], "IN_DEV");
    assert!(heartbeat["last_heartbeat_at"].is_number());

    repo.write_file(
        Path::new(worktree),
        "http-flow.txt",
        "from HTTP lifecycle\n",
    );
    repo.commit_all(Path::new(worktree), "implement http lifecycle");
    let (status, submitted) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/submit"),
            Some(json!({"summary": "implemented over HTTP"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["status"], "IN_REVIEW");
    assert_eq!(submitted["outcome"], "passed");
    assert_eq!(submitted["evidence"]["passed"], true);
    assert_eq!(submitted["evidence"]["commit_count"], 1);
    assert_eq!(submitted["review_round"], 1);

    let (status, handoff) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/handoffs"),
            Some(json!({
                "source_session_id": "sess-1",
                "progress_summary": "implementation ready for review",
                "changed_files": ["http-flow.txt"],
                "key_decisions": "use the real local Git engine",
                "remaining_risks": "none known",
                "next_actions": "architect review",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{handoff}");
    assert_eq!(handoff["version"], 1);
    assert_eq!(handoff["source_session_id"], "sess-1");
    let (status, latest) = http
        .get(&format!(
            "/api/work-packages/{work_package_id}/handoffs/latest"
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(latest["id"], handoff["id"]);

    let (status, session2) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/sessions"),
            Some(json!({
                "harness": "dsh",
                "session_id": "sess-2",
                "seat": "lead",
                "token_used": 0,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session2}");
    assert_eq!(session2["seq"], 2);
    assert_eq!(session2["status"], "ACTIVE");

    let (status, rejected) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/review"),
            Some(json!({"decision": "reject", "comment": "please update the evidence"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["action"], "rejected");
    assert_eq!(rejected["status"], "IN_DEV");
    assert_eq!(rejected["review_round"], 2);
    assert!(rejected["decision"].is_null());

    repo.write_file(
        Path::new(worktree),
        "http-flow.txt",
        "updated from HTTP lifecycle\n",
    );
    repo.commit_all(Path::new(worktree), "address review comment");
    let (status, resubmitted) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/submit"),
            Some(json!({"summary": "review comment addressed"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resubmitted}");
    assert_eq!(resubmitted["status"], "IN_REVIEW");
    assert_eq!(resubmitted["review_round"], 2);

    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/review"),
            Some(json!({"decision": "approve", "comment": "LGTM"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["action"], "approved");
    assert_eq!(approved["status"], "DONE");
    assert_eq!(approved["merge"]["outcome"], "merged");
    assert!(approved["worktree_path"].is_null());
    assert!(approved["branch_name"].is_null());
    let integrated = repo.git(
        &repo.repo,
        &["show", &format!("{integration_branch}:http-flow.txt")],
    );
    assert_eq!(integrated, "updated from HTTP lifecycle\n");

    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "COMPLETED");

    let (status, cleanup) = http
        .post(&format!("/api/initiatives/{initiative_id}/cleanup"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{cleanup}");
    assert_eq!(cleanup["initiative_id"], initiative_id);
    assert_eq!(cleanup["removed_worktrees"], json!([]));
    assert_eq!(cleanup["removed_branches"], json!([]));
    assert_eq!(cleanup["pruned"], true);

    let (status, summary) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["initiatives"]["completed"], 1);
    assert_eq!(summary["initiatives"]["active"], 0);
    assert_eq!(summary["work_packages"]["total"], 1);
    assert_eq!(summary["work_packages"]["by_status"]["DONE"], 1);
    assert_eq!(summary["decisions"]["open"], 0);
    assert!(summary["latest_event_id"].as_i64().unwrap() > 0);
    let (status, decisions) = http.get("/api/decisions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(decisions, json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_api_maps_errors_validates_dag_and_preserves_pause_resume_state() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    let (status, missing) = http.get("/api/initiatives/999999").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not found")
    );
    let (status, unknown_route) = http.get("/api/no-such-route").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(unknown_route["error"]["code"], "not_found");
    let (status, wrong_method) = http.post("/api/status", None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(wrong_method["error"]["code"], "method_not_allowed");

    let bad_json = http
        .client
        .post(http.url("/api/initiatives"))
        .header("content-type", "application/json")
        .body("{broken")
        .send()
        .await
        .expect("send invalid JSON");
    assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
    let bad_json: Value = serde_json::from_str(&bad_json.text().await.unwrap()).unwrap();
    assert_eq!(bad_json["error"]["code"], "validation_error");

    let (status, invalid) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# invalid",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid["error"]["code"], "validation_error");
    assert!(
        invalid["error"]["message"]
            .as_str()
            .unwrap()
            .contains("title")
    );

    let create = json!({
        "code": "REQ-ERR",
        "title": "Error mapping and control",
        "repo_path": repo_path,
        "base_branch": "main",
        "blueprint_markdown": "# Error mapping",
    });
    let (status, initiative) = http.post("/api/initiatives", Some(create.clone())).await;
    assert_eq!(status, StatusCode::OK, "{initiative}");
    let initiative_id = initiative["id"].as_i64().unwrap();
    let (status, duplicate) = http.post("/api/initiatives", Some(create)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(duplicate["error"]["code"], "conflict");
    assert!(
        duplicate["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );

    let (status, _) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/lock-blueprint"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cycle_path = format!("/api/initiatives/{initiative_id}/work-packages");
    let (status, cycle) = http
        .post(
            &cycle_path,
            Some(json!({
                "work_packages": [
                    {"code": "CYC-A", "title": "A", "depends_on": ["CYC-B"]},
                    {"code": "CYC-B", "title": "B", "depends_on": ["CYC-A"]},
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{cycle}");
    assert_eq!(cycle["error"]["code"], "validation_error");
    assert!(
        cycle["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cycle")
    );
    let (_, after_cycle) = http.get(&cycle_path).await;
    assert_eq!(after_cycle, json!([]));

    let (status, batch) = http
        .post(
            &cycle_path,
            Some(json!({
                "work_packages": [
                    {"code": "ERR-A", "title": "A"},
                    {"code": "ERR-B", "title": "B", "depends_on": ["ERR-A"]},
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{batch}");
    assert_eq!(batch[0]["status"], "READY_FOR_DEV");
    assert_eq!(batch[1]["status"], "BLOCKED_BY_DEP");
    let a_id = batch[0]["id"].as_i64().unwrap();
    let b_id = batch[1]["id"].as_i64().unwrap();

    let (status, blocked_claim) = http
        .post(&format!("/api/work-packages/{b_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(blocked_claim["error"]["code"], "conflict");
    let (status, premature_review) = http
        .post(
            &format!("/api/work-packages/{a_id}/review"),
            Some(json!({"decision": "approve"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(premature_review["error"]["code"], "conflict");
    let (status, missing_review_decision) = http
        .post(
            &format!("/api/work-packages/{a_id}/review"),
            Some(json!({"comment": "missing decision"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(missing_review_decision["error"]["code"], "validation_error");

    let (status, claimed) = http
        .post(&format!("/api/work-packages/{a_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, duplicate_claim) = http
        .post(&format!("/api/work-packages/{a_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(duplicate_claim["error"]["code"], "conflict");

    let (status, paused) = http.post("/api/control/pause", None).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["globally_paused"], true);
    assert_eq!(paused["changed_initiatives"].as_array().unwrap().len(), 1);
    assert_eq!(paused["changed_initiatives"][0]["status"], "PAUSED");
    let (status, status_paused) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_paused["globally_paused"], true);
    assert_eq!(status_paused["initiatives"]["active"], 0);
    assert_eq!(status_paused["initiatives"]["paused"], 1);
    assert_eq!(status_paused["work_packages"]["by_status"]["IN_DEV"], 1);
    assert_eq!(
        status_paused["work_packages"]["by_status"]["BLOCKED_BY_DEP"],
        1
    );
    let (status, blocked_new) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "blocked by pause",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# blocked",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(blocked_new["error"]["code"], "conflict");
    let (status, blocked_package) = http
        .post(
            &cycle_path,
            Some(json!({"work_packages": [{"title": "blocked while paused"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(blocked_package["error"]["code"], "conflict");

    let (status, resumed) = http.post("/api/control/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["globally_paused"], false);
    assert_eq!(resumed["changed_initiatives"][0]["status"], "ACTIVE");
    let (status, status_resumed) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_resumed["globally_paused"], false);
    assert_eq!(status_resumed["initiatives"]["active"], 1);
    let (_, package_after_resume) = http.get(&format!("/api/work-packages/{a_id}")).await;
    assert_eq!(package_after_resume["status"], "IN_DEV");
    assert!(package_after_resume["worktree_path"].is_string());

    let (status, cancelled) = http
        .post(&format!("/api/initiatives/{initiative_id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled["status"], "CANCELLED");
    let (_, final_a) = http.get(&format!("/api/work-packages/{a_id}")).await;
    assert_eq!(final_a["status"], "CANCELLED");
    assert!(final_a["worktree_path"].is_null());
    let (_, final_b) = http.get(&format!("/api/work-packages/{b_id}")).await;
    assert_eq!(final_b["status"], "CANCELLED");
    let branches = repo.git(
        &repo.repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/hub-wp",
        ],
    );
    assert!(
        !branches.contains("ERR-A"),
        "temporary branch should be cleaned: {branches}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_reports_live_sse_subscriber_count_before_and_after_disconnect() {
    let server = TestServer::start().await;
    let http = &server.http;

    let (status, before) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["sse_subscribers"], 0);

    let stream = open_sse(http, "/api/events", None).await;
    let (status, connected) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(connected["sse_subscribers"], 1);
    assert!(connected["globally_paused"].is_boolean());
    assert!(connected["latest_event_id"].is_null());

    drop(stream);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, after) = http.get("/api/status").await;
        assert_eq!(status, StatusCode::OK);
        if after["sse_subscribers"] == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "SSE subscriber count did not return to zero after disconnect: {after}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_reports_sse_subscribers_by_client_and_releases_slots_on_disconnect() {
    let server = TestServer::start().await;
    let http = &server.http;
    let kinds = [
        "dsh_bridge",
        "pi_bridge",
        "codex_bridge",
        "claude_bridge",
        "dashboard",
        "panel",
        "wait",
        "desktop",
        "other",
    ];

    let (status, before) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["sse_subscribers"], 0);
    let empty = before["sse_subscribers_by_client"]
        .as_object()
        .expect("sse_subscribers_by_client object");
    assert_eq!(
        empty.len(),
        9,
        "all nine client kinds must always be present"
    );
    for kind in kinds {
        assert_eq!(empty.get(kind), Some(&json!(0)), "{kind} must start at 0");
    }

    // Known kinds, mixed-case spelling, an unknown value and a missing value.
    let bridge = open_sse(http, "/api/events?client=dsh_bridge", None).await;
    let pi_bridge = open_sse(http, "/api/events?client=pi_bridge", None).await;
    let codex_bridge = open_sse(http, "/api/events?client=codex_bridge", None).await;
    let claude_bridge = open_sse(http, "/api/events?client=claude_bridge", None).await;
    let dashboard = open_sse(http, "/api/events?client=Dashboard", None).await;
    let panel = open_sse(http, "/api/events?client=panel", None).await;
    let wait = open_sse(http, "/api/events?client=wait", None).await;
    let desktop = open_sse(http, "/api/events?client=desktop", None).await;
    let unknown = open_sse(http, "/api/events?client=carrier-pigeon", None).await;
    let missing = open_sse(http, "/api/events", None).await;

    let (status, connected) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        connected["sse_subscribers"], 10,
        "total must stay compatible"
    );
    let by_client = connected["sse_subscribers_by_client"]
        .as_object()
        .expect("by-client counts while connected");
    assert_eq!(by_client.len(), 9);
    assert_eq!(by_client["dsh_bridge"], 1);
    assert_eq!(
        by_client["pi_bridge"], 1,
        "pi_bridge is its own SSE client kind"
    );
    assert_eq!(
        by_client["codex_bridge"], 1,
        "codex_bridge is its own SSE client kind"
    );
    assert_eq!(
        by_client["claude_bridge"], 1,
        "claude_bridge is its own SSE client kind"
    );
    assert_eq!(
        by_client["dashboard"], 1,
        "client kind is normalized case-insensitively"
    );
    assert_eq!(by_client["panel"], 1);
    assert_eq!(by_client["wait"], 1);
    assert_eq!(by_client["desktop"], 1);
    assert_eq!(
        by_client["other"], 2,
        "unknown and missing clients both count as other"
    );
    assert_eq!(
        by_client
            .values()
            .map(|count| count.as_u64().unwrap())
            .sum::<u64>(),
        10
    );
    assert_eq!(
        connected["sse_subscribers"].as_u64(),
        Some(
            by_client
                .values()
                .map(|count| count.as_u64().unwrap())
                .sum::<u64>()
        ),
        "sse_subscribers must equal the sum of the nine client kinds: {connected}"
    );

    drop(bridge);
    drop(pi_bridge);
    drop(unknown);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, partial) = http.get("/api/status").await;
        assert_eq!(status, StatusCode::OK);
        if partial["sse_subscribers"] == 7
            && partial["sse_subscribers_by_client"]["dsh_bridge"] == 0
            && partial["sse_subscribers_by_client"]["pi_bridge"] == 0
            && partial["sse_subscribers_by_client"]["codex_bridge"] == 1
            && partial["sse_subscribers_by_client"]["claude_bridge"] == 1
            && partial["sse_subscribers_by_client"]["other"] == 1
        {
            let partial_sum = partial["sse_subscribers_by_client"]
                .as_object()
                .expect("by-client counts after partial disconnect")
                .values()
                .map(|count| count.as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(
                partial["sse_subscribers"].as_u64(),
                Some(partial_sum),
                "sse_subscribers must equal the sum of the nine client kinds: {partial}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "disconnected SSE clients must release their per-client slots: {partial}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop(dashboard);
    drop(panel);
    drop(wait);
    drop(desktop);
    drop(missing);
    drop(codex_bridge);
    drop(claude_bridge);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, after) = http.get("/api/status").await;
        assert_eq!(status, StatusCode::OK);
        let counts = after["sse_subscribers_by_client"]
            .as_object()
            .expect("by-client counts after disconnect");
        if after["sse_subscribers"] == 0
            && counts.len() == 9
            && counts.values().all(|count| count == 0)
        {
            let after_sum = counts
                .values()
                .map(|count| count.as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(
                after["sse_subscribers"].as_u64(),
                Some(after_sum),
                "sse_subscribers must equal the sum of the nine client kinds: {after}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "every per-client slot must return to zero after disconnect: {after}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_replays_last_event_id_pushes_live_filters_and_keepalive() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-SSE",
                "title": "SSE replay",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# SSE",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{initiative}");
    let initiative_id = initiative["id"].as_i64().unwrap();
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({"work_packages": [{"code": "SSE-WP", "title": "SSE package"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let work_package_id = packages[0]["id"].as_i64().unwrap();
    let (status, _) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/lock-blueprint"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, snapshot) = http.get("/api/status").await;
    assert_eq!(snapshot["latest_event_id"], 4);

    let mut stream = open_sse(http, "/api/events", Some(2)).await;
    let first = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(first["id"], 3);
    assert_eq!(first["event_type"], "blueprint_locked");
    let second = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(second["id"], 4);
    assert_eq!(second["event_type"], "work_package_state_changed");
    assert_eq!(second.pointer("/payload/to"), Some(&json!("READY_FOR_DEV")));

    let (status, claimed) = http
        .post(&format!("/api/work-packages/{work_package_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let live = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(live["id"], 5);
    assert_eq!(live["event_type"], "work_package_claimed");
    assert_eq!(live["work_package_id"], work_package_id);
    assert_eq!(live["actor"], "lead");
    assert_eq!(live["initiative_id"], initiative_id);
    drop(stream);

    let (status, second_initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "missed event while disconnected",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# missed",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second_initiative}");

    let mut query_replay = open_sse(http, "/api/events?after_id=5", None).await;
    let replayed = query_replay.next_event(Duration::from_secs(2)).await;
    assert_eq!(replayed["id"], 6);
    assert_eq!(replayed["event_type"], "initiative_created");
    drop(query_replay);

    let filter_path = format!(
        "/api/events?after_id=4&initiative={initiative_id}&work_package={work_package_id}&seat=lead&event_type=work_package_claimed,gate_passed"
    );
    let mut filtered = open_sse(http, &filter_path, None).await;
    let filtered_event = filtered.next_event(Duration::from_secs(2)).await;
    assert_eq!(filtered_event["id"], 5);
    assert_eq!(filtered_event["event_type"], "work_package_claimed");
    let (status, _) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "unrelated event must be filtered",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# unrelated",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let absent = timeout(
        Duration::from_millis(350),
        filtered.next_event(Duration::from_secs(2)),
    )
    .await;
    assert!(
        absent.is_err(),
        "combined SSE filters should suppress unrelated events"
    );
    drop(filtered);

    let (_, status_now) = http.get("/api/status").await;
    let latest_now = status_now["latest_event_id"].as_i64().unwrap();
    let mut idle = open_sse(http, &format!("/api/events?after_id={latest_now}"), None).await;
    let keepalive = idle.wait_for_keepalive(Duration::from_secs(2)).await;
    assert!(keepalive.contains(": keep-alive"));

    let (status, invalid_filter) = timeout(
        Duration::from_secs(2),
        http.get("/api/events?event_type=not_a_real_event"),
    )
    .await
    .expect("invalid SSE filter should fail promptly");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_filter["error"]["code"], "validation_error");
    let (status, invalid_seat) = timeout(
        Duration::from_secs(2),
        http.get("/api/events?seat=not-a-seat"),
    )
    .await
    .expect("invalid seat filter should fail promptly");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(invalid_seat["error"]["code"], "validation_error");
    let invalid_header = timeout(
        Duration::from_secs(2),
        http.client
            .get(http.url("/api/events"))
            .header("Last-Event-ID", "not-a-number")
            .send(),
    )
    .await
    .expect("invalid Last-Event-ID should fail promptly")
    .expect("send invalid Last-Event-ID");
    assert_eq!(invalid_header.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_observes_global_pause_and_resume_events() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let mut stream = open_sse(http, &format!("/api/events?after_id={cursor}"), None).await;

    let (status, paused) = http.post("/api/control/pause", None).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    let pause_event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(pause_event["event_type"], "initiative_paused");
    assert_eq!(pause_event["initiative_id"], initiative_id);
    assert_eq!(pause_event["payload"]["to"], "PAUSED");
    let (_, status_json) = http.get("/api/status").await;
    assert_eq!(status_json["globally_paused"], true);
    assert_eq!(status_json["initiatives"]["paused"], 1);
    let (status, blocked) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "pause blocks creation",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# blocked",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(blocked["error"]["code"], "conflict");

    let (status, resumed) = http.post("/api/control/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    let resume_event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(resume_event["event_type"], "initiative_resumed");
    assert_eq!(resume_event["initiative_id"], initiative_id);
    assert_eq!(resume_event["payload"]["to"], "ACTIVE");
    let (_, status_json) = http.get("/api/status").await;
    assert_eq!(status_json["globally_paused"], false);
    assert_eq!(status_json["initiatives"]["active"], 1);

    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({"work_packages": [{"code": "AFTER-RESUME", "title": "after resume"}]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let next = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(next["event_type"], "work_package_created");
    assert_eq!(
        next["id"].as_i64().unwrap(),
        resume_event["id"].as_i64().unwrap() + 1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase3_read_routes_blueprint_revision_and_single_package_pause() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-PHASE3",
                "title": "Phase 3 route support",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# Initial blueprint\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{initiative}");
    let initiative_id = initiative["id"].as_i64().unwrap();
    let blueprint_path = format!("/api/initiatives/{initiative_id}/blueprint");

    let (status, revised) = http
        .request(
            Method::PUT,
            &blueprint_path,
            Some(json!({"blueprint_markdown": "# Revised blueprint\n"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["blueprint_markdown"], "# Revised blueprint\n");
    assert_eq!(revised["blueprint_version"], 2);
    assert_eq!(revised["blueprint_locked"], false);

    let (status, forbidden) = http
        .request(
            Method::PUT,
            &blueprint_path,
            Some(json!({"seat": "lead", "blueprint_markdown": "# forbidden edit"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
    assert_eq!(forbidden["error"]["code"], "forbidden");
    let (status, bad_seat) = http
        .request(
            Method::PUT,
            &blueprint_path,
            Some(json!({"seat": "nobody", "blueprint_markdown": "# invalid seat"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_seat}");
    assert_eq!(bad_seat["error"]["code"], "validation_error");

    let (status, locked) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/lock-blueprint"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{locked}");
    assert_eq!(locked["blueprint_locked"], true);
    assert_eq!(locked["blueprint_version"], 2);
    let (status, locked_update) = http
        .request(
            Method::PUT,
            &blueprint_path,
            Some(json!({"blueprint_markdown": "# cannot edit after lock"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{locked_update}");
    assert_eq!(locked_update["error"]["code"], "conflict");
    let (_, unchanged) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(unchanged["blueprint_markdown"], "# Revised blueprint\n");
    assert_eq!(unchanged["blueprint_version"], 2);

    let package = add_work_package(http, initiative_id, "PHASE3-WP").await;
    let work_package_id = package["id"].as_i64().unwrap();
    assert_eq!(package["status"], "READY_FOR_DEV");

    let (status, paused) = http
        .post(&format!("/api/work-packages/{work_package_id}/pause"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["status"], "PAUSED");
    assert_eq!(paused["paused_from"], "READY_FOR_DEV");
    let (status, resumed) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/resume"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], "READY_FOR_DEV");
    assert!(resumed["paused_from"].is_null());

    let sessions_path = format!("/api/work-packages/{work_package_id}/sessions");
    let handoffs_path = format!("/api/work-packages/{work_package_id}/handoffs");
    let (status, empty_sessions) = http.get(&sessions_path).await;
    assert_eq!(status, StatusCode::OK, "{empty_sessions}");
    assert_eq!(empty_sessions["sessions"], json!([]));
    assert_eq!(empty_sessions["should_rotate"], false);
    let (status, empty_handoffs) = http.get(&handoffs_path).await;
    assert_eq!(status, StatusCode::OK, "{empty_handoffs}");
    assert_eq!(empty_handoffs, json!([]));

    let (status, initiative_timeline) = http
        .get(&format!("/api/initiatives/{initiative_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK, "{initiative_timeline}");
    let initiative_events = initiative_timeline.as_array().unwrap();
    let event_types: Vec<&str> = initiative_events
        .iter()
        .filter_map(|event| event["event_type"].as_str())
        .collect();
    for expected in [
        "initiative_created",
        "blueprint_updated",
        "blueprint_locked",
        "work_package_paused",
        "work_package_resumed",
    ] {
        assert!(
            event_types.contains(&expected),
            "initiative timeline should contain {expected}: {event_types:?}"
        );
    }
    assert!(
        initiative_events
            .windows(2)
            .all(|pair| pair[0]["id"].as_i64() < pair[1]["id"].as_i64())
    );
    let (status, package_timeline) = http
        .get(&format!("/api/work-packages/{work_package_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK, "{package_timeline}");
    let package_events = package_timeline.as_array().unwrap();
    assert!(
        package_events
            .iter()
            .all(|event| event["work_package_id"] == work_package_id)
    );
    let package_event_types: Vec<&str> = package_events
        .iter()
        .filter_map(|event| event["event_type"].as_str())
        .collect();
    assert!(package_event_types.contains(&"work_package_created"));
    assert!(package_event_types.contains(&"work_package_paused"));
    assert!(package_event_types.contains(&"work_package_resumed"));

    let (status, claimed) = http
        .post(&format!("/api/work-packages/{work_package_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["status"], "IN_DEV");
    let (status, session) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "phase3-sess-1",
                "seat": "lead",
                "token_used": 400_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let (status, sessions) = http.get(&sessions_path).await;
    assert_eq!(status, StatusCode::OK, "{sessions}");
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(sessions["sessions"][0]["session_id"], "phase3-sess-1");
    assert_eq!(sessions["should_rotate"], true);

    let (status, _) = http
        .post(
            &sessions_path,
            Some(json!({"session_id": "phase3-sess-1", "token_used": 10})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, sessions) = http.get(&sessions_path).await;
    assert_eq!(sessions["should_rotate"], false);

    let handoff_body = |session_id: &str, summary: &str| {
        json!({
            "source_session_id": session_id,
            "progress_summary": summary,
            "changed_files": ["src/server/handlers.rs"],
            "key_decisions": "phase-based Git orchestration",
            "remaining_risks": "none",
            "next_actions": "continue review",
        })
    };
    let (status, first_handoff) = http
        .post(
            &handoffs_path,
            Some(handoff_body("phase3-sess-1", "first handoff")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first_handoff}");
    assert_eq!(first_handoff["version"], 1);
    let (status, sessions) = http.get(&sessions_path).await;
    assert_eq!(status, StatusCode::OK, "{sessions}");
    assert_eq!(sessions["sessions"][0]["status"], "ROTATED");
    assert_eq!(sessions["should_rotate"], false);
    let (status, handoffs) = http.get(&handoffs_path).await;
    assert_eq!(status, StatusCode::OK, "{handoffs}");
    assert_eq!(handoffs.as_array().unwrap().len(), 1);
    assert_eq!(handoffs[0]["version"], 1);

    let (status, second_session) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "phase3-sess-2",
                "seat": "lead",
                "token_used": 400_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second_session}");
    let (_, sessions) = http.get(&sessions_path).await;
    assert_eq!(sessions["should_rotate"], true);
    let (status, second_handoff) = http
        .post(
            &handoffs_path,
            Some(handoff_body("phase3-sess-2", "second handoff")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second_handoff}");
    assert_eq!(second_handoff["version"], 2);
    let (status, handoffs) = http.get(&handoffs_path).await;
    assert_eq!(status, StatusCode::OK, "{handoffs}");
    let versions: Vec<i64> = handoffs
        .as_array()
        .unwrap()
        .iter()
        .map(|handoff| handoff["version"].as_i64().unwrap())
        .collect();
    assert_eq!(versions, vec![1, 2]);
    let (_, sessions) = http.get(&sessions_path).await;
    assert_eq!(sessions["should_rotate"], false);

    for path in [
        "/api/work-packages/999999/sessions".to_owned(),
        "/api/work-packages/999999/handoffs".to_owned(),
        "/api/initiatives/999999/timeline".to_owned(),
        "/api/work-packages/999999/timeline".to_owned(),
    ] {
        let (status, missing) = http.get(&path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {missing}");
        assert_eq!(missing["error"]["code"], "not_found");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initiative_pause_and_resume_routes_freeze_and_restore_packages() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-ONE-STOP",
                "title": "单需求急停",
                "repo_path": repo.repo.to_string_lossy(),
                "base_branch": "main",
                "blueprint_markdown": "# 单需求急停\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{initiative}");
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [
                    {"code": "STOP-A", "title": "冻结 A", "depends_on": []},
                    {"code": "STOP-B", "title": "冻结 B", "depends_on": []}
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let (status, _) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/lock-blueprint"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let pause_path = format!("/api/initiatives/{initiative_id}/pause");
    let resume_path = format!("/api/initiatives/{initiative_id}/resume");
    let (status, paused) = http.post(&pause_path, None).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["id"], json!(initiative_id));
    assert_eq!(paused["status"], json!("PAUSED"));
    let paused_updated_at = paused["updated_at"].as_i64().expect("updated_at");
    for package in packages.as_array().expect("packages") {
        let id = package["id"].as_i64().expect("package id");
        let (status, frozen) = http.get(&format!("/api/work-packages/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{frozen}");
        assert_eq!(frozen["status"], json!("PAUSED"));
        assert_eq!(frozen["paused_from"], json!("READY_FOR_DEV"));
    }
    let (status, again) = http.post(&pause_path, None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["status"], json!("PAUSED"));
    assert_eq!(again["updated_at"], json!(paused_updated_at));

    let (status, resumed) = http.post(&resume_path, None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], json!("ACTIVE"));
    let resumed_updated_at = resumed["updated_at"].as_i64().expect("updated_at");
    for package in packages.as_array().expect("packages") {
        let id = package["id"].as_i64().expect("package id");
        let (status, restored) = http.get(&format!("/api/work-packages/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{restored}");
        assert_eq!(restored["status"], json!("READY_FOR_DEV"));
        assert!(restored["paused_from"].is_null());
    }
    let (status, again) = http.post(&resume_path, None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["status"], json!("ACTIVE"));
    assert_eq!(again["updated_at"], json!(resumed_updated_at));

    let (_, timeline) = http
        .get(&format!("/api/initiatives/{initiative_id}/timeline"))
        .await;
    let event_types: Vec<&str> = timeline
        .as_array()
        .expect("timeline")
        .iter()
        .filter_map(|event| event["event_type"].as_str())
        .collect();
    assert!(event_types.contains(&"initiative_paused"));
    assert!(event_types.contains(&"initiative_resumed"));

    let (status, missing) = http.post("/api/initiatives/999999/pause", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["error"]["code"], json!("not_found"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execution_anomaly_http_marks_error_lead_failed_and_keeps_blocked_lead_active() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "ANOMALY-HTTP").await;
    let package_id = package["id"].as_i64().unwrap();
    let _claimed = claim_and_commit(http, &repo, &package).await;

    let sessions_path = format!("/api/work-packages/{package_id}/sessions");
    let (status, lead) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "lead-http-1",
                "seat": "lead",
                "token_used": 123,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{lead}");
    assert_eq!(lead["status"], "ACTIVE");
    let (status, arch) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "antigravity",
                "session_id": "arch-http-1",
                "seat": "architect",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{arch}");
    assert_eq!(arch["status"], "ACTIVE");

    let escalate_path = format!("/api/work-packages/{package_id}/escalate");
    let (status, decision) = http
        .post(
            &escalate_path,
            Some(json!({
                "kind": "execution_anomaly",
                "anomaly": "error",
                "detail": "model stream aborted",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["kind"], "EXECUTION_ANOMALY");
    let decision_id = decision["id"].as_i64().expect("decision id");
    let (_, blocked) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(blocked["status"], "BLOCKED_ON_HUMAN");

    let (status, listed) = http.get(&sessions_path).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let sessions = listed["sessions"].as_array().expect("sessions array");
    let stored_lead = sessions
        .iter()
        .find(|session| session["session_id"] == "lead-http-1")
        .expect("lead session");
    assert_eq!(stored_lead["status"], "FAILED");
    assert!(
        stored_lead["ended_at"].as_i64().is_some(),
        "FAILED lead session must have ended_at: {stored_lead}"
    );
    let stored_arch = sessions
        .iter()
        .find(|session| session["session_id"] == "arch-http-1")
        .expect("architect session");
    assert_eq!(stored_arch["status"], "ACTIVE");
    assert!(stored_arch["ended_at"].is_null());

    let (status, active_sessions) = http.get("/api/sessions?status=ACTIVE").await;
    assert_eq!(status, StatusCode::OK);
    let active_ids: Vec<&str> = active_sessions
        .as_array()
        .expect("active sessions")
        .iter()
        .filter_map(|session| session["session_id"].as_str())
        .collect();
    assert!(active_ids.contains(&"arch-http-1"), "{active_ids:?}");
    assert!(!active_ids.contains(&"lead-http-1"), "{active_ids:?}");
    let (status, failed_sessions) = http.get("/api/sessions?status=FAILED").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        failed_sessions
            .as_array()
            .expect("failed sessions")
            .iter()
            .any(|session| session["session_id"] == "lead-http-1"),
        "{failed_sessions}"
    );

    // The owner restores the package to IN_DEV; the FAILED lead freed the slot.
    let (status, resolved) = http
        .post(
            &format!("/api/decisions/{decision_id}/resolve"),
            Some(json!({"action": "ACCEPT_ADVICE", "comment": "继续执行"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["status"], "RESOLVED");
    let (_, restored) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(restored["status"], "IN_DEV");
    let (status, successor) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "lead-http-2",
                "seat": "lead",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{successor}");
    assert_eq!(successor["status"], "ACTIVE");
    assert_eq!(successor["seq"], 3);

    // A pending-input (blocked) anomaly must keep the new lead session ACTIVE.
    let (status, blocked_decision) = http
        .post(
            &escalate_path,
            Some(json!({
                "kind": "execution_anomaly",
                "anomaly": "blocked",
                "detail": "等待人工确认",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{blocked_decision}");
    assert_eq!(blocked_decision["kind"], "EXECUTION_ANOMALY");
    let (_, listed) = http.get(&sessions_path).await;
    let sessions = listed["sessions"].as_array().expect("sessions array");
    let successor_after = sessions
        .iter()
        .find(|session| session["session_id"] == "lead-http-2")
        .expect("successor session");
    assert_eq!(successor_after["status"], "ACTIVE");
    assert!(successor_after["ended_at"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tier_decision_http_contract_and_mcp_client_isolation() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "TIER-HTTP").await;
    let package_id = package["id"].as_i64().unwrap();
    let _ = claim_and_commit(http, &repo, &package).await;

    let escalate_path = format!("/api/work-packages/{package_id}/escalate");
    let (status, human) = http
        .post(
            &escalate_path,
            Some(json!({
                "kind": "blueprint_boundary",
                "seat": "lead",
                "background": "蓝图未覆盖该边界",
                "options": ["扩展蓝图", "取消工作包"],
                "architect_advice": "请主人裁定",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{human}");
    assert_eq!(human["owner_tier"], "HUMAN");
    assert_eq!(human["trigger_source"], "blueprint_boundary");
    assert!(human["escalated_from_tier"].is_null());
    let human_id = human["id"].as_i64().unwrap();

    let (status, listed) = http.get("/api/decisions?owner_tier=HUMAN").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let (status, listed_architect) = http.get("/api/decisions?owner_tier=ARCHITECT").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed_architect, json!([]));
    let (status, invalid) = http.get("/api/decisions?owner_tier=GOD").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

    let (status, status_body) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["decisions"]["open"], 1);
    assert_eq!(status_body["decisions"]["resolved"], 0);
    assert_eq!(status_body["decisions"]["open_human"], 1);
    assert_eq!(status_body["decisions"]["open_architect"], 0);

    // The mcp-architect client is hard-rejected on the owner route.
    let response = http
        .client
        .post(http.url(&format!("/api/decisions/{human_id}/resolve")))
        .header("X-Agent-Hub-Client", "mcp-architect")
        .json(&json!({"action": "DIRECTIVE", "comment": "MCP 越权"}))
        .send()
        .await
        .expect("mcp resolve request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("error body");
    assert_eq!(body["error"]["code"], "forbidden");
    let (_, still_open) = http
        .get(&format!("/api/work-packages/{package_id}"))
        .await;
    assert_eq!(still_open["status"], "BLOCKED_ON_HUMAN");

    // The architect route cannot touch HUMAN-tier decisions.
    let (status, rejected) = http
        .post(
            &format!("/api/decisions/{human_id}/architect-resolve"),
            Some(json!({"action": "RESET_RETRIES_AND_CONTINUE", "comment": "越权"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{rejected}");

    let (status, resolved) = http
        .post(
            &format!("/api/decisions/{human_id}/resolve"),
            Some(json!({"action": "DIRECTIVE", "comment": "按原方案继续"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["status"], "RESOLVED");
    assert_eq!(resolved["resolved_by"], "owner");

    // A technical execution error is routed to the ARCHITECT tier over HTTP.
    let (status, decision) = http
        .post(
            &escalate_path,
            Some(json!({
                "kind": "execution_anomaly",
                "anomaly": "error",
                "detail": "stream aborted",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["owner_tier"], "ARCHITECT");
    assert_eq!(decision["trigger_source"], "execution_anomaly_error");
    assert_eq!(decision["raw_evidence"], "stream aborted");
    let decision_id = decision["id"].as_i64().unwrap();

    let (status, filtered) = http
        .get("/api/decisions?owner_tier=ARCHITECT&status=OPEN")
        .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    let (_, status_body) = http.get("/api/status").await;
    assert_eq!(status_body["decisions"]["open"], 1);
    assert_eq!(status_body["decisions"]["resolved"], 1);
    assert_eq!(status_body["decisions"]["open_human"], 0);
    assert_eq!(status_body["decisions"]["open_architect"], 1);

    // architect-resolve requires a non-empty comment.
    let (status, bad_comment) = http
        .post(
            &format!("/api/decisions/{decision_id}/architect-resolve"),
            Some(json!({"action": "RESET_RETRIES_AND_CONTINUE", "comment": "   "})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_comment}");

    // The architect route is the allowed channel for the MCP client marker.
    let response = http
        .client
        .post(http.url(&format!(
            "/api/decisions/{decision_id}/architect-resolve"
        )))
        .header("X-Agent-Hub-Client", "mcp-architect")
        .json(&json!({
            "action": "RESET_RETRIES_AND_CONTINUE",
            "comment": "按指引修复后继续",
        }))
        .send()
        .await
        .expect("architect resolve request");
    assert_eq!(response.status(), StatusCode::OK);
    let resolved: Value = response.json().await.expect("resolved decision");
    assert_eq!(resolved["status"], "RESOLVED");
    assert_eq!(resolved["resolved_by"], "architect");
    let (_, package_after) = http
        .get(&format!("/api/work-packages/{package_id}"))
        .await;
    assert_eq!(package_after["status"], "IN_DEV");
    assert_eq!(package_after["architect_interventions"], 1);

    // Second technical anomaly (timeout) → ARCHITECT; escalate in place to HUMAN.
    let (status, decision) = http
        .post(
            &escalate_path,
            Some(json!({
                "kind": "execution_anomaly",
                "anomaly": "timeout",
                "detail": "timed out",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["owner_tier"], "ARCHITECT");
    assert_eq!(decision["trigger_source"], "execution_anomaly_timeout");
    let decision_id = decision["id"].as_i64().unwrap();

    let (status, escalated) = http
        .post(
            &format!("/api/decisions/{decision_id}/escalate"),
            Some(json!({
                "human_summary": "执行超时需要人工确认",
                "impact": "工作包保持阻塞",
                "why_human": "需要主人决定是否继续",
                "option_effects": {"继续": "重新执行", "取消": "停止交付"},
                "options": ["继续", "取消"],
                "architect_advice": "建议继续",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{escalated}");
    assert_eq!(escalated["status"], "OPEN");
    assert_eq!(escalated["owner_tier"], "HUMAN");
    assert_eq!(escalated["escalated_from_tier"], "ARCHITECT");
    assert!(escalated["escalated_at"].is_number());
    assert_eq!(escalated["human_brief"]["summary"], "执行超时需要人工确认");
    assert_eq!(escalated["human_brief"]["impact"], "工作包保持阻塞");
    assert_eq!(
        escalated["human_brief"]["why_human"],
        "需要主人决定是否继续"
    );
    assert_eq!(escalated["human_brief"]["option_effects"]["继续"], "重新执行");
    assert_eq!(escalated["options"], json!(["继续", "取消"]));
    assert_eq!(escalated["architect_advice"], "建议继续");

    let (status, timeline) = http
        .get(&format!("/api/work-packages/{package_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK, "{timeline}");
    let has_escalation_event = timeline
        .as_array()
        .unwrap()
        .iter()
        .any(|event| {
            event["event_type"] == "decision_escalated_to_human"
                && event["payload"]["decision_id"] == decision_id
        });
    assert!(has_escalation_event, "missing escalation event: {timeline}");

    // After escalation the architect route is forbidden.
    let (status, forbidden) = http
        .post(
            &format!("/api/decisions/{decision_id}/architect-resolve"),
            Some(json!({"action": "DIRECTIVE", "comment": "越权"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
    let (status, status_body) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_body["decisions"]["open"], 1);
    assert_eq!(status_body["decisions"]["open_human"], 1);
    assert_eq!(status_body["decisions"]["open_architect"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_http_patch_persists_and_refreshes_running_thresholds() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;

    let (status, initial) = http.get("/api/config").await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["handoff_token_threshold"], 400_000);
    assert_eq!(initial["handoff_round_threshold"], 3);
    assert_eq!(initial["max_architect_interventions"], 2);
    assert_eq!(initial["max_concurrency"], 3);

    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "CONFIG-HTTP").await;
    let package_id = package["id"].as_i64().unwrap();
    let _ = claim_and_commit(http, &repo, &package).await;
    let sessions_path = format!("/api/work-packages/{package_id}/sessions");
    let (status, session) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "cfg-sess",
                "seat": "lead",
                "token_used": 120_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    // A passing gate increments rounds_in_session to 1.
    let _ = submit_for_review(http, package_id).await;
    let (status, listed) = http.get(&sessions_path).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["should_rotate"], false);

    let patch = |body: Value| {
        http.client
            .request(Method::PATCH, http.url("/api/config"))
            .json(&body)
    };
    let response = patch(json!({
        "handoff_token_threshold": 100_000,
        "handoff_round_threshold": 5,
    }))
    .send()
    .await
    .expect("patch config");
    assert_eq!(response.status(), StatusCode::OK);
    let patched: Value = response.json().await.unwrap();
    assert_eq!(patched["handoff_token_threshold"], 100_000);
    assert_eq!(patched["handoff_round_threshold"], 5);
    assert_eq!(patched["max_architect_interventions"], 2);

    let (status, current) = http.get("/api/config").await;
    assert_eq!(status, StatusCode::OK, "{current}");
    assert_eq!(current["handoff_token_threshold"], 100_000);
    assert_eq!(current["handoff_round_threshold"], 5);
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(
        listed["should_rotate"], true,
        "PATCH refreshes the running/read-pool HubConfig immediately"
    );

    // Raising the token threshold leaves rotation to the round threshold.
    let response = patch(json!({
        "handoff_token_threshold": 200_000,
        "handoff_round_threshold": 1,
    }))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(listed["should_rotate"], true, "round threshold is live too");

    let response = patch(json!({"handoff_round_threshold": 2}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(listed["should_rotate"], false);

    for invalid in [
        json!({"handoff_token_threshold": 0}),
        json!({"handoff_round_threshold": 0}),
        json!({"handoff_token_threshold": -1}),
        json!({"handoff_round_threshold": "4"}),
        json!({"max_concurrency": 1}),
    ] {
        let response = patch(invalid.clone()).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }
    let (_, still) = http.get("/api/config").await;
    assert_eq!(still["handoff_token_threshold"], 200_000);
    assert_eq!(still["handoff_round_threshold"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_report_http_upserts_and_aggregates_by_seat_model_and_work_package() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package_one = add_work_package(http, initiative_id, "USAGE-HTTP-1").await;
    let package_two = add_work_package(http, initiative_id, "USAGE-HTTP-2").await;
    let p1 = package_one["id"].as_i64().unwrap();
    let p2 = package_two["id"].as_i64().unwrap();

    let report = |work_package_id: Option<i64>,
                  seat: &str,
                  session_id: &str,
                  model: &str,
                  input: u64,
                  output: u64,
                  cache_read: u64,
                  cache_write: u64,
                  peak: u64,
                  turns: u64| {
        json!({
            "initiative_id": initiative_id,
            "work_package_id": work_package_id,
            "seat": seat,
            "session_id": session_id,
            "harness": if seat == "lead" { "dsh" } else { "antigravity" },
            "model": model,
            "input_tokens": input,
            "output_tokens": output,
            "cache_read_tokens": cache_read,
            "cache_write_tokens": cache_write,
            "context_peak_tokens": peak,
            "turns_count": turns,
            "source": "exact_events",
        })
    };

    let (status, first) = http
        .post(
            "/api/usage/report",
            Some(report(Some(p1), "lead", "s1", "m-a", 100, 20, 80, 10, 200, 2)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["seat"], "lead");
    let first_id = first["id"].as_i64().unwrap();
    let (status, replaced) = http
        .post(
            "/api/usage/report",
            Some(report(Some(p1), "lead", "s1", "m-a", 150, 30, 80, 10, 250, 3)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(
        replaced["id"].as_i64().unwrap(),
        first_id,
        "same logical key upserts the same row"
    );
    assert_eq!(replaced["input_tokens"], 150);
    assert_eq!(replaced["turns_count"], 3);

    for body in [
        report(Some(p1), "architect", "s2", "m-b", 40, 5, 60, 0, 120, 1),
        report(Some(p2), "lead", "s3", "m-a", 50, 10, 0, 0, 50, 1),
        report(None, "architect", "s2", "m-b", 10, 1, 0, 0, 10, 1),
    ] {
        let (status, body) = http.post("/api/usage/report", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let (status, usage) = http
        .get(&format!("/api/initiatives/{initiative_id}/usage"))
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["initiative_id"], initiative_id);
    assert_eq!(usage["total"]["entries"], 4);
    assert_eq!(usage["total"]["input_tokens"], 250);
    assert_eq!(usage["total"]["output_tokens"], 46);
    assert_eq!(usage["total"]["cache_read_tokens"], 140);
    assert_eq!(usage["total"]["cache_write_tokens"], 10);
    assert_eq!(usage["total"]["total_tokens"], 446);
    assert_eq!(usage["total"]["turns_count"], 6);
    assert_eq!(usage["total"]["context_peak_tokens"], 250);
    assert!((usage["total"]["cache_hit_rate"].as_f64().unwrap() - 0.35).abs() < 1e-9);

    assert_eq!(usage["by_seat"]["lead"]["input_tokens"], 200);
    assert_eq!(usage["by_seat"]["lead"]["turns_count"], 4);
    assert_eq!(usage["by_seat"]["lead"]["context_peak_tokens"], 250);
    assert_eq!(usage["by_seat"]["architect"]["input_tokens"], 50);
    assert_eq!(usage["by_seat"]["architect"]["output_tokens"], 6);
    assert_eq!(usage["by_seat"]["architect"]["cache_read_tokens"], 60);
    assert_eq!(usage["by_seat"]["architect"]["turns_count"], 2);
    assert_eq!(usage["by_seat"]["architect"]["context_peak_tokens"], 120);
    assert_eq!(usage["by_model"]["m-a"]["input_tokens"], 200);
    assert_eq!(usage["by_model"]["m-a"]["entries"], 2);
    assert_eq!(usage["by_model"]["m-b"]["input_tokens"], 50);
    assert_eq!(usage["initiative_overhead"]["input_tokens"], 10);
    assert_eq!(usage["initiative_overhead"]["output_tokens"], 1);
    assert_eq!(usage["initiative_overhead"]["entries"], 1);

    let by_wp = usage["by_work_package"].as_array().expect("by_work_package");
    assert_eq!(by_wp.len(), 2);
    let wp1 = by_wp.iter().find(|item| item["work_package_id"] == p1).unwrap();
    assert_eq!(wp1["work_package_code"], "USAGE-HTTP-1");
    assert_eq!(wp1["total"]["input_tokens"], 190);
    assert_eq!(wp1["total"]["output_tokens"], 35);
    assert_eq!(wp1["total"]["cache_read_tokens"], 140);
    assert_eq!(wp1["total"]["cache_write_tokens"], 10);
    assert_eq!(wp1["total"]["turns_count"], 4);
    assert_eq!(wp1["total"]["context_peak_tokens"], 250);
    assert_eq!(wp1["total"]["entries"], 2);
    assert_eq!(wp1["lead"]["input_tokens"], 150);
    assert_eq!(wp1["architect"]["input_tokens"], 40);
    assert_eq!(wp1["architect"]["output_tokens"], 5);
    let wp2 = by_wp.iter().find(|item| item["work_package_id"] == p2).unwrap();
    assert_eq!(wp2["total"]["input_tokens"], 50);
    assert_eq!(wp2["total"]["entries"], 1);
    assert_eq!(wp2["architect"]["entries"], 0);

    // Validation: missing initiative, cross-initiative work package, bad payloads.
    let (status, missing) = http
        .post(
            "/api/usage/report",
            Some(report(Some(p1), "lead", "s1", "m-a", 1, 1, 0, 0, 1, 1)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "sanity: valid report first");
    assert_eq!(missing["initiative_id"], initiative_id);
    let (status, _not_found) = http
        .get("/api/initiatives/999999/usage")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, other) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "other usage initiative",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# other",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    let other_id = other["id"].as_i64().unwrap();
    let mut cross = report(Some(p1), "lead", "s1", "m-a", 1, 1, 0, 0, 1, 1);
    cross["initiative_id"] = json!(other_id);
    let (status, cross_error) = http.post("/api/usage/report", Some(cross)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{cross_error}");

    let mut missing_initiative = report(None, "lead", "s1", "m-a", 1, 1, 0, 0, 1, 1);
    missing_initiative["initiative_id"] = json!(999_999);
    let (status, missing_error) = http
        .post("/api/usage/report", Some(missing_initiative))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing_error}");

    let mut empty_session = report(Some(p1), "lead", "s1", "m-a", 1, 1, 0, 0, 1, 1);
    empty_session["session_id"] = json!("   ");
    let (status, empty_error) = http.post("/api/usage/report", Some(empty_session)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{empty_error}");

    let mut negative = report(Some(p1), "lead", "s1", "m-a", 1, 1, 0, 0, 1, 1);
    negative["input_tokens"] = json!(-5);
    let (status, negative_error) = http.post("/api/usage/report", Some(negative)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{negative_error}");

    // Missing Antigravity logs are reported honestly over HTTP too.
    let (status, sync) = http
        .post(
            "/api/usage/sync-architect",
            Some(json!({
                "initiative_id": initiative_id,
                "conversation_id": "no-such-conversation-id",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{sync}");
    assert_eq!(sync["collected"], false);
    assert_eq!(sync["entries_written"], 0);
    assert_eq!(sync["matched_conversations"], json!([]));
    assert_eq!(sync["total"]["total_tokens"], 0);
    assert!(sync["reason"].as_str().is_some_and(|reason| !reason.is_empty()));

    let (status, traversal) = http
        .post(
            "/api/usage/sync-architect",
            Some(json!({
                "initiative_id": initiative_id,
                "conversation_id": "../escape",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{traversal}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_rejection_breaker_is_human_only_and_mcp_owner_route_is_403() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "REVIEW-403").await;
    let package_id = package["id"].as_i64().unwrap();
    let claimed = claim_and_commit(http, &repo, &package).await;
    let worktree = worktree_path(&claimed);

    let mut final_review = Value::Null;
    for round in 1..=3_u32 {
        if round > 1 {
            repo.write_file(
                &worktree,
                &format!("review-round-{round}.txt"),
                &format!("review round {round}\n"),
            );
            repo.commit_all(&worktree, &format!("address review round {round}"));
        }
        let _ = submit_for_review(http, package_id).await;
        let (status, rejected) = http
            .post(
                &format!("/api/work-packages/{package_id}/review"),
                Some(json!({
                    "decision": "reject",
                    "comment": format!("审阅打回 {round}：补充证据"),
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{rejected}");
        assert_eq!(rejected["action"], "rejected");
        if round < 3 {
            assert_eq!(rejected["status"], "IN_DEV", "{rejected}");
            assert!(rejected["decision"].is_null(), "{rejected}");
        } else {
            final_review = rejected;
        }
    }

    assert_eq!(final_review["status"], "BLOCKED_ON_HUMAN", "{final_review}");
    assert_eq!(final_review["review_round"], 3, "{final_review}");
    let decision = &final_review["decision"];
    assert_eq!(decision["owner_tier"], "HUMAN", "{decision}");
    assert_eq!(decision["trigger_source"], "review_rejection", "{decision}");
    let decision_id = decision["id"].as_i64().expect("breaker decision id");

    let (status, listed) = http
        .get("/api/decisions?status=OPEN&owner_tier=HUMAN")
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    assert_eq!(listed[0]["id"], decision_id);
    let (status, listed_architect) = http
        .get("/api/decisions?status=OPEN&owner_tier=ARCHITECT")
        .await;
    assert_eq!(status, StatusCode::OK, "{listed_architect}");
    assert_eq!(listed_architect, json!([]));

    // The reviewer route cannot resolve a review-rejection breaker.
    let (status, forbidden) = http
        .post(
            &format!("/api/decisions/{decision_id}/architect-resolve"),
            Some(json!({
                "action": "RESET_RETRIES_AND_CONTINUE",
                "comment": "审阅席越权处理审阅打回",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{forbidden}");
    assert_eq!(forbidden["error"]["code"], "forbidden");

    // The mcp-architect client marker is hard-rejected on the owner route.
    let response = http
        .client
        .post(http.url(&format!("/api/decisions/{decision_id}/resolve")))
        .header("X-Agent-Hub-Client", "mcp-architect")
        .json(&json!({
            "action": "RESET_RETRIES_AND_CONTINUE",
            "comment": "MCP 越权批主人裁决",
        }))
        .send()
        .await
        .expect("mcp owner-route request");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = response.json().await.expect("forbidden body");
    assert_eq!(body["error"]["code"], "forbidden");

    let (status, still_blocked) = http
        .get(&format!("/api/work-packages/{package_id}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{still_blocked}");
    assert_eq!(still_blocked["status"], "BLOCKED_ON_HUMAN");
    assert_eq!(still_blocked["architect_interventions"], 0);
    let (_, status_body) = http.get("/api/status").await;
    assert_eq!(status_body["decisions"]["open"], 1);
    assert_eq!(status_body["decisions"]["open_human"], 1);
    assert_eq!(status_body["decisions"]["open_architect"], 0);

    // Only the owner route can resolve it; reviewer budget stays untouched.
    let (status, resolved) = http
        .post(
            &format!("/api/decisions/{decision_id}/resolve"),
            Some(json!({
                "action": "RESET_RETRIES_AND_CONTINUE",
                "comment": "主人裁定：按新意见继续推进",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["status"], "RESOLVED");
    assert_eq!(resolved["resolved_by"], "owner");
    assert_eq!(resolved["owner_tier"], "HUMAN");
    let (_, after) = http
        .get(&format!("/api/work-packages/{package_id}"))
        .await;
    assert_eq!(after["status"], "IN_DEV", "{after}");
    assert_eq!(after["review_round"], 0, "{after}");
    assert_eq!(after["architect_interventions"], 0, "{after}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v040_e2e_escalation_sse_threshold_sync_and_dual_seat_usage() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "V040-E2E").await;
    let package_id = package["id"].as_i64().unwrap();
    let _ = claim_and_commit(http, &repo, &package).await;

    // (1) Unified runtime thresholds: GET defaults, PATCH refreshes should_rotate.
    let (status, initial_config) = http.get("/api/config").await;
    assert_eq!(status, StatusCode::OK, "{initial_config}");
    assert_eq!(initial_config["handoff_token_threshold"], 400_000);
    assert_eq!(initial_config["handoff_round_threshold"], 3);
    assert_eq!(initial_config["max_architect_interventions"], 2);

    let sessions_path = format!("/api/work-packages/{package_id}/sessions");
    let (status, session) = http
        .post(
            &sessions_path,
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "v040-e2e-lead",
                "seat": "lead",
                "token_used": 120_000,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(listed["should_rotate"], false, "{listed}");

    let patch = |body: Value| {
        http.client
            .request(Method::PATCH, http.url("/api/config"))
            .json(&body)
    };
    let response = patch(json!({
        "handoff_token_threshold": 100_000,
        "handoff_round_threshold": 5,
    }))
    .send()
    .await
    .expect("patch config");
    assert_eq!(response.status(), StatusCode::OK);
    let patched: Value = response.json().await.unwrap();
    assert_eq!(patched["handoff_token_threshold"], 100_000);
    assert_eq!(patched["handoff_round_threshold"], 5);
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(
        listed["should_rotate"], true,
        "the bridge/shared threshold change must immediately refresh should_rotate: {listed}"
    );
    let response = patch(json!({"handoff_token_threshold": 400_000})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, listed) = http.get(&sessions_path).await;
    assert_eq!(listed["should_rotate"], false, "{listed}");
    let response = patch(json!({"handoff_token_threshold": 0})).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // (2) Dual-seat token ledger: report both seats + overhead, then aggregate.
    let report = |work_package_id: Option<i64>,
                  seat: &str,
                  session_id: &str,
                  model: &str,
                  input: u64,
                  output: u64,
                  cache_read: u64,
                  cache_write: u64,
                  peak: u64,
                  turns: u64| {
        json!({
            "initiative_id": initiative_id,
            "work_package_id": work_package_id,
            "seat": seat,
            "session_id": session_id,
            "harness": if seat == "lead" { "dsh" } else { "antigravity" },
            "model": model,
            "input_tokens": input,
            "output_tokens": output,
            "cache_read_tokens": cache_read,
            "cache_write_tokens": cache_write,
            "context_peak_tokens": peak,
            "turns_count": turns,
            "source": if seat == "lead" { "exact_events" } else { "transcript" },
        })
    };
    for body in [
        report(
            Some(package_id),
            "lead",
            "v040-e2e-lead",
            "lead-model",
            100,
            20,
            80,
            10,
            200,
            2,
        ),
        report(
            Some(package_id),
            "architect",
            "v040-e2e-arch",
            "arch-model",
            40,
            5,
            60,
            0,
            120,
            1,
        ),
        report(
            None,
            "architect",
            "v040-e2e-arch",
            "arch-model",
            10,
            1,
            0,
            0,
            10,
            1,
        ),
    ] {
        let (status, entry) = http.post("/api/usage/report", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{entry}");
    }
    let (status, usage) = http
        .get(&format!("/api/initiatives/{initiative_id}/usage"))
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["total"]["entries"], 3, "{usage}");
    assert_eq!(usage["total"]["input_tokens"], 150);
    assert_eq!(usage["total"]["output_tokens"], 26);
    assert_eq!(usage["total"]["cache_read_tokens"], 140);
    assert_eq!(usage["total"]["cache_write_tokens"], 10);
    assert_eq!(usage["total"]["total_tokens"], 326);
    assert_eq!(usage["total"]["turns_count"], 4);
    assert_eq!(usage["total"]["context_peak_tokens"], 200);
    let expected_rate = 140.0 / (150.0 + 140.0 + 10.0);
    assert!(
        (usage["total"]["cache_hit_rate"].as_f64().unwrap() - expected_rate).abs() < 1e-9,
        "{usage}"
    );
    assert_eq!(usage["by_seat"]["lead"]["total_tokens"], 210);
    assert_eq!(usage["by_seat"]["lead"]["turns_count"], 2);
    assert_eq!(usage["by_seat"]["lead"]["context_peak_tokens"], 200);
    assert_eq!(usage["by_seat"]["architect"]["total_tokens"], 116);
    assert_eq!(usage["by_seat"]["architect"]["output_tokens"], 6);
    assert_eq!(usage["by_seat"]["architect"]["cache_read_tokens"], 60);
    assert_eq!(usage["by_seat"]["architect"]["context_peak_tokens"], 120);
    assert_eq!(usage["by_model"]["lead-model"]["total_tokens"], 210);
    assert_eq!(usage["by_model"]["arch-model"]["total_tokens"], 116);
    assert_eq!(usage["initiative_overhead"]["total_tokens"], 11);
    assert_eq!(usage["initiative_overhead"]["entries"], 1);
    let by_wp = usage["by_work_package"].as_array().expect("by_work_package");
    assert_eq!(by_wp.len(), 1, "{usage}");
    assert_eq!(by_wp[0]["work_package_id"], package_id);
    assert_eq!(by_wp[0]["total"]["input_tokens"], 140);
    assert_eq!(by_wp[0]["total"]["output_tokens"], 25);
    assert_eq!(by_wp[0]["lead"]["input_tokens"], 100);
    assert_eq!(by_wp[0]["architect"]["input_tokens"], 40);

    // Missing Antigravity transcripts are reported honestly, never fabricated.
    let (status, sync) = http
        .post(
            "/api/usage/sync-architect",
            Some(json!({
                "initiative_id": initiative_id,
                "conversation_id": "v040-missing-transcript",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{sync}");
    assert_eq!(sync["collected"], false);
    assert_eq!(sync["entries_written"], 0);
    assert_eq!(sync["total"]["total_tokens"], 0);

    // (3) Technical error -> ARCHITECT tier; in-place escalation refreshes
    // status counts, tier-filtered lists, and dashboard/panel SSE streams.
    let (status, decision) = http
        .post(
            &format!("/api/work-packages/{package_id}/escalate"),
            Some(json!({
                "kind": "execution_anomaly",
                "anomaly": "error",
                "detail": "构建环境临时故障",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    assert_eq!(decision["owner_tier"], "ARCHITECT", "{decision}");
    assert_eq!(decision["trigger_source"], "execution_anomaly_error");
    let decision_id = decision["id"].as_i64().unwrap();
    let (_, before) = http.get("/api/status").await;
    assert_eq!(before["decisions"]["open_architect"], 1);
    assert_eq!(before["decisions"]["open_human"], 0);
    let latest = before["latest_event_id"].as_i64().expect("timeline cursor");
    let mut dashboard = open_sse(
        http,
        &format!("/api/events?client=dashboard&after_id={latest}"),
        None,
    )
    .await;
    let mut panel = open_sse(
        http,
        &format!("/api/events?client=panel&after_id={latest}"),
        None,
    )
    .await;

    let (status, escalated) = http
        .post(
            &format!("/api/decisions/{decision_id}/escalate"),
            Some(json!({
                "human_summary": "构建环境临时故障，需要主人确认是否继续",
                "impact": "工作包保持阻塞，修复后才能继续交付",
                "why_human": "需要主人决定是否修复环境或取消工作包",
                "options": ["修复环境后继续", "取消工作包"],
                "architect_advice": "建议修复环境后继续",
                "option_effects": {
                    "修复环境后继续": "恢复推进",
                    "取消工作包": "停止交付",
                },
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{escalated}");
    assert_eq!(escalated["status"], "OPEN");
    assert_eq!(escalated["owner_tier"], "HUMAN");
    assert_eq!(escalated["escalated_from_tier"], "ARCHITECT");
    assert_eq!(escalated["human_brief"]["summary"], "构建环境临时故障，需要主人确认是否继续");
    assert_eq!(escalated["human_brief"]["option_effects"]["修复环境后继续"], "恢复推进");

    for (label, stream) in [("dashboard", &mut dashboard), ("panel", &mut panel)] {
        let event = loop {
            let event = stream.next_event(Duration::from_secs(3)).await;
            if event["event_type"] == "decision_escalated_to_human" {
                break event;
            }
        };
        assert_eq!(event["work_package_id"], json!(package_id), "{label}: {event}");
        assert_eq!(event["actor"], "architect", "{label}: {event}");
        assert_eq!(event["payload"]["decision_id"], json!(decision_id));
        assert_eq!(event["payload"]["owner_tier"], "HUMAN");
        assert_eq!(event["payload"]["escalated_from_tier"], "ARCHITECT");
        assert_eq!(
            event["payload"]["human_brief"]["summary"],
            "构建环境临时故障，需要主人确认是否继续"
        );
    }

    let (_, after) = http.get("/api/status").await;
    assert_eq!(after["decisions"]["open"], 1, "{after}");
    assert_eq!(after["decisions"]["open_human"], 1, "{after}");
    assert_eq!(after["decisions"]["open_architect"], 0, "{after}");
    let (status, human_list) = http
        .get("/api/decisions?status=OPEN&owner_tier=HUMAN")
        .await;
    assert_eq!(status, StatusCode::OK, "{human_list}");
    assert_eq!(human_list.as_array().unwrap().len(), 1);
    assert_eq!(human_list[0]["id"], decision_id);
    let (status, architect_list) = http
        .get("/api/decisions?status=OPEN&owner_tier=ARCHITECT")
        .await;
    assert_eq!(status, StatusCode::OK, "{architect_list}");
    assert_eq!(architect_list, json!([]));
    let (status, blocked) = http
        .post(
            &format!("/api/decisions/{decision_id}/architect-resolve"),
            Some(json!({
                "action": "RESET_RETRIES_AND_CONTINUE",
                "comment": "升级后审阅席不得再处理",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{blocked}");
}

async fn claimed_event(http: &TestHttp, work_package_id: i64) -> Value {
    let (status, events) = http
        .get(&format!("/api/work-packages/{work_package_id}/timeline"))
        .await;
    assert_eq!(status, StatusCode::OK, "{events}");
    events
        .as_array()
        .expect("timeline array")
        .iter()
        .find(|event| event["event_type"] == json!("work_package_claimed"))
        .unwrap_or_else(|| panic!("missing work_package_claimed event: {events}"))
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_accepts_optional_harness_and_records_attribution_in_event_payload() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    // First initiative: explicit attributions from the two delivery bridges.
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let pi_pkg = add_work_package(http, initiative_id, "CLAIM-PI").await;
    let dsh_pkg = add_work_package(http, initiative_id, "CLAIM-DSH").await;

    let pi_id = pi_pkg["id"].as_i64().unwrap();
    let (status, claimed_pi) = http
        .post(
            &format!("/api/work-packages/{pi_id}/claim"),
            Some(json!({"harness": "  pi_agent  "})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed_pi}");
    assert_eq!(claimed_pi["status"], "IN_DEV");
    assert_eq!(
        claimed_pi["claimed_harness"],
        json!("pi_agent"),
        "harness is trimmed and persisted on the work package"
    );
    let event = claimed_event(http, pi_id).await;
    assert_eq!(
        event["payload"]["harness"],
        json!("pi_agent"),
        "work_package_claimed payload records the claiming harness: {event}"
    );
    assert_eq!(event["payload"]["from"], json!("READY_FOR_DEV"));
    assert_eq!(event["payload"]["to"], json!("IN_DEV"));
    let (status, fetched) = http.get(&format!("/api/work-packages/{pi_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["claimed_harness"], json!("pi_agent"));

    let dsh_id = dsh_pkg["id"].as_i64().unwrap();
    let (status, claimed_dsh) = http
        .post(
            &format!("/api/work-packages/{dsh_id}/claim"),
            Some(json!({"harness": "dsh_desktop"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed_dsh}");
    assert_eq!(claimed_dsh["claimed_harness"], json!("dsh_desktop"));
    let event = claimed_event(http, dsh_id).await;
    assert_eq!(event["payload"]["harness"], json!("dsh_desktop"));

    // Second initiative: backward-compatible bodies without a harness value.
    let second = create_locked_initiative(http, &repo_path).await;
    let second_id = second["id"].as_i64().unwrap();
    let empty_pkg = add_work_package(http, second_id, "CLAIM-NOBODY").await;
    let null_pkg = add_work_package(http, second_id, "CLAIM-NULL").await;
    let blank_pkg = add_work_package(http, second_id, "CLAIM-BLANK").await;

    for (package, body, label) in [
        (&empty_pkg, None, "empty body"),
        (&null_pkg, Some(json!({"harness": null})), "null harness"),
        (&blank_pkg, Some(json!({"harness": "   "})), "blank harness"),
    ] {
        let package_id = package["id"].as_i64().unwrap();
        let (status, claimed) = http
            .post(
                &format!("/api/work-packages/{package_id}/claim"),
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{label}: {claimed}");
        assert_eq!(claimed["status"], "IN_DEV", "{label}: {claimed}");
        assert!(
            claimed["claimed_harness"].is_null(),
            "{label} must leave claimed_harness NULL: {claimed}"
        );
        let event = claimed_event(http, package_id).await;
        assert!(
            event["payload"]["harness"].is_null(),
            "{label} must record a null harness in the event payload: {event}"
        );
    }

}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_rejects_malformed_json_without_touching_the_work_package() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "CLAIM-BAD-JSON").await;
    let package_id = package["id"].as_i64().unwrap();

    let response = http
        .client
        .post(http.url(&format!("/api/work-packages/{package_id}/claim")))
        .header("content-type", "application/json")
        .body("{not-json")
        .send()
        .await
        .expect("send malformed claim");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = response.json().await.expect("error body");
    assert_eq!(body["error"]["code"], json!("validation_error"), "{body}");

    let (status, fetched) = http.get(&format!("/api/work-packages/{package_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fetched["status"], "READY_FOR_DEV",
        "a malformed claim body must not transition the package: {fetched}"
    );
    assert!(fetched["claimed_harness"].is_null());
    assert!(
        fetched["worktree_path"].is_null(),
        "no worktree is allocated for a rejected claim body: {fetched}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_report_accepts_optional_harness_and_groups_by_harness() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();

    let base = |session_id: &str, model: &str, input: u64| {
        json!({
            "initiative_id": initiative_id,
            "seat": "lead",
            "session_id": session_id,
            "model": model,
            "input_tokens": input,
            "output_tokens": 1,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0,
            "context_peak_tokens": input,
            "turns_count": 1,
        })
    };

    let (status, pi_entry) = http
        .post(
            "/api/usage/report",
            Some(json!({
                "initiative_id": initiative_id,
                "seat": "lead",
                "session_id": "pi-session",
                "harness": "pi_agent",
                "model": "m-pi",
                "input_tokens": 10,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{pi_entry}");
    assert_eq!(pi_entry["harness"], json!("pi_agent"));

    let (status, omitted) = http
        .post("/api/usage/report", Some(base("omit-session", "m-omit", 20)))
        .await;
    assert_eq!(status, StatusCode::OK, "{omitted}");
    assert!(
        omitted["harness"].is_null(),
        "omitting harness stores NULL: {omitted}"
    );

    let mut blank = base("blank-session", "m-blank", 30);
    blank["harness"] = json!("   ");
    let (status, blank_entry) = http.post("/api/usage/report", Some(blank)).await;
    assert_eq!(status, StatusCode::OK, "{blank_entry}");
    assert!(blank_entry["harness"].is_null());

    let mut explicit_null = base("null-session", "m-null", 40);
    explicit_null["harness"] = Value::Null;
    let (status, null_entry) = http.post("/api/usage/report", Some(explicit_null)).await;
    assert_eq!(status, StatusCode::OK, "{null_entry}");
    assert!(null_entry["harness"].is_null());

    let (status, usage) = http
        .get(&format!("/api/initiatives/{initiative_id}/usage"))
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["total"]["entries"], 4);
    assert_eq!(usage["total"]["input_tokens"], 100);
    assert_eq!(usage["by_harness"]["pi_agent"]["input_tokens"], 10);
    assert_eq!(usage["by_harness"]["pi_agent"]["entries"], 1);
    assert_eq!(
        usage["by_harness"]["unknown"]["input_tokens"], 90,
        "rows without a harness aggregate under unknown: {usage}"
    );
    assert_eq!(usage["by_harness"]["unknown"]["entries"], 3);

    // Same logical key: providing a harness later updates the attribution,
    // while a follow-up report without one keeps the recorded harness.
    let (status, attributed) = http
        .post(
            "/api/usage/report",
            Some(json!({
                "initiative_id": initiative_id,
                "seat": "lead",
                "session_id": "omit-session",
                "harness": "dsh_desktop",
                "model": "m-omit",
                "input_tokens": 25,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{attributed}");
    assert_eq!(attributed["id"], omitted["id"], "same row is upserted");
    assert_eq!(attributed["harness"], json!("dsh_desktop"));

    let (status, preserved) = http
        .post("/api/usage/report", Some(base("omit-session", "m-omit", 26)))
        .await;
    assert_eq!(status, StatusCode::OK, "{preserved}");
    assert_eq!(preserved["id"], omitted["id"]);
    assert_eq!(
        preserved["harness"],
        json!("dsh_desktop"),
        "an omitted harness keeps the previously recorded attribution"
    );
    let (status, usage) = http
        .get(&format!("/api/initiatives/{initiative_id}/usage"))
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["total"]["entries"], 4);
    assert_eq!(usage["by_harness"]["dsh_desktop"]["input_tokens"], 26);
    assert_eq!(usage["by_harness"]["dsh_desktop"]["entries"], 1);
    assert_eq!(usage["by_harness"]["unknown"]["input_tokens"], 70);
    assert_eq!(usage["by_harness"]["unknown"]["entries"], 2);
    assert_eq!(usage["by_harness"]["pi_agent"]["entries"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn patch_initiative_updates_max_concurrency_and_emits_sse_event() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let path = format!("/api/initiatives/{initiative_id}");

    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let mut stream = open_sse(http, &format!("/api/events?after_id={cursor}"), None).await;

    let (status, updated) = http.patch(&path, Some(json!({ "max_concurrency": 5 }))).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["max_concurrency"], 5);

    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], "initiative_concurrency_updated");
    assert_eq!(event["initiative_id"], initiative_id);
    assert_eq!(event["payload"]["from"], 3);
    assert_eq!(event["payload"]["to"], 5);

    // Invalid payloads return 400.
    for bad in [json!({ "max_concurrency": 0 }), json!({}), json!(null)] {
        let (status, err) = http
            .patch(&path, if bad.is_null() { None } else { Some(bad) })
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    }

    // Allowed on PAUSED.
    let (status, _) = http.post(&format!("{path}/pause"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, paused_updated) = http.patch(&path, Some(json!({ "max_concurrency": 2 }))).await;
    assert_eq!(status, StatusCode::OK, "{paused_updated}");
    assert_eq!(paused_updated["max_concurrency"], 2);
    let (status, _) = http.post(&format!("{path}/resume"), None).await;
    assert_eq!(status, StatusCode::OK);

    // Rejected on COMPLETED.
    let (status, _) = http.post(&format!("{path}/complete"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, err) = http.patch(&path, Some(json!({ "max_concurrency": 4 }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn complete_initiative_auto_syncs_architect_usage_and_ignores_missing_brain_dir() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    // Case 1: brain dir does not exist -> completion still succeeds cleanly.
    let empty_init = create_locked_initiative(http, &repo_path).await;
    let empty_id = empty_init["id"].as_i64().unwrap();
    let (status, completed_empty) = http
        .post(&format!("/api/initiatives/{empty_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed_empty}");
    assert_eq!(completed_empty["status"], "COMPLETED");

    // Case 2: transcript exists in isolated brain dir -> complete auto-syncs architect tokens.
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "AUTO-SYNC-1").await;
    let package_id = package["id"].as_i64().unwrap();
    let _claimed = claim_and_commit(http, &repo, &package).await;
    let _ = submit_for_review(http, package_id).await;
    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({ "decision": "approve", "comment": "LGTM" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");

    let log_dir = server
        .brain_dir()
        .join("conv-auto-sync")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&log_dir).expect("mkdir synthetic transcript dir");
    let lines = [
        json!({
            "step_index": 0,
            "type": "PLANNER_RESPONSE",
            "model": "gemini-test",
            "input_tokens": 1200,
            "cache_read_tokens": 800,
            "output_tokens": 150,
            "tool_calls": [{
                "name": "mcp_agent-hub_hub_get_initiative",
                "args": { "id": initiative_id }
            }],
        }),
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "model": "gemini-test",
            "input_tokens": 500,
            "cache_read_tokens": 300,
            "output_tokens": 90,
            "tool_calls": [{
                "name": "mcp_agent-hub_hub_review_work_package",
                "args": { "work_package_id": package_id, "decision": "approve" }
            }],
        }),
    ];
    let body = lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(log_dir.join("transcript.jsonl"), format!("{body}\n")).expect("write transcript");

    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "COMPLETED");

    let (status, usage) = http
        .get(&format!("/api/initiatives/{initiative_id}/usage"))
        .await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    assert_eq!(usage["by_seat"]["architect"]["input_tokens"], 1700);
    assert_eq!(usage["by_seat"]["architect"]["output_tokens"], 240);
    assert_eq!(usage["by_seat"]["architect"]["cache_read_tokens"], 1100);
    assert_eq!(usage["by_seat"]["architect"]["total_tokens"], 3040);
    assert_eq!(usage["by_work_package"][0]["architect"]["input_tokens"], 500);
    assert_eq!(usage["initiative_overhead"]["input_tokens"], 1200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dsh_sessions_cleanup_validates_state_checks_bridge_and_dispatches_sse_event() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "DSH-CLN-1").await;
    let package_id = package["id"].as_i64().unwrap();
    let _claimed = claim_and_commit(http, &repo, &package).await;
    let (status, _) = http
        .post(
            &format!("/api/work-packages/{package_id}/sessions"),
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "hub-wp-cln-1",
                "seat": "lead",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cleanup_path = format!("/api/initiatives/{initiative_id}/dsh-sessions/cleanup");

    // Rejects invalid action.
    let (status, err) = http
        .post(&cleanup_path, Some(json!({ "action": "wipe" })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // Rejects ACTIVE initiative.
    let (status, err) = http
        .post(&cleanup_path, Some(json!({ "action": "archive" })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");

    // Finish WP and complete initiative.
    let _ = submit_for_review(http, package_id).await;
    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({ "decision": "approve", "comment": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (status, _) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    // Offline DSH bridge returns 409 Conflict.
    let (status, offline) = http
        .post(&cleanup_path, Some(json!({ "action": "archive" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{offline}");

    // Connected dsh_bridge SSE receives the ephemeral dsh_sessions_cleanup event.
    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let mut stream = open_sse(
        http,
        &format!("/api/events?client=dsh_bridge&after_id={cursor}"),
        None,
    )
    .await;
    // Give the server a moment to register the SSE subscriber slot.
    tokio::time::sleep(Duration::from_millis(80)).await;

    let (status, resp) = http
        .post(&cleanup_path, Some(json!({ "action": "delete" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["dispatched"], true);
    assert_eq!(resp["action"], "delete");
    assert_eq!(resp["session_count"], 1);
    assert_eq!(resp["work_package_count"], 1);

    let (event_name, payload) = stream.next_named_event(Duration::from_secs(2)).await;
    assert_eq!(event_name, "dsh_sessions_cleanup");
    assert_eq!(payload["action"], "delete");
    assert_eq!(payload["initiative_id"], initiative_id);
    assert_eq!(payload["session_ids"], json!(["hub-wp-cln-1"]));
    assert_eq!(payload["work_package_codes"], json!(["DSH-CLN-1"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dsh_sessions_cleanup_wait_ms_roundtrips_bridge_receipt_and_degrades_on_timeout() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "DSH-CLN-WAIT").await;
    let package_id = package["id"].as_i64().unwrap();
    let _claimed = claim_and_commit(http, &repo, &package).await;
    let (status, registered) = http
        .post(
            &format!("/api/work-packages/{package_id}/sessions"),
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "hub-wp-wait-1",
                "seat": "lead",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    let _ = submit_for_review(http, package_id).await;
    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({ "decision": "approve", "comment": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");

    let cleanup_path = format!("/api/initiatives/{initiative_id}/dsh-sessions/cleanup");
    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let mut stream = open_sse(
        http,
        &format!("/api/events?client=dsh_bridge&after_id={cursor}"),
        None,
    )
    .await;
    // Give the server a moment to register the SSE subscriber slot.
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 1) wait_ms = 0 keeps the legacy immediate response while the SSE command
    // still carries a correlation request_id.
    let (status, immediate) = http
        .post(
            &cleanup_path,
            Some(json!({ "action": "archive", "wait_ms": 0 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{immediate}");
    assert_eq!(immediate["dispatched"], true);
    assert_eq!(immediate["completed"], false);
    assert_eq!(immediate["timed_out"], false);
    assert_eq!(immediate["action"], "archive");
    assert_eq!(immediate["session_count"], 1);
    assert!(immediate["requested"].is_null());
    let (event_name, payload) = stream.next_named_event(Duration::from_secs(2)).await;
    assert_eq!(event_name, "dsh_sessions_cleanup");
    let immediate_request_id = payload["request_id"]
        .as_str()
        .expect("SSE command must carry request_id")
        .to_owned();
    assert!(!immediate_request_id.is_empty());
    assert_eq!(payload["session_ids"], json!(["hub-wp-wait-1"]));
    // No waiter is registered for wait_ms = 0: its receipt is accepted: false.
    let (status, ack) = http
        .post(
            "/api/dsh-sessions/cleanup-result",
            Some(json!({
                "request_id": immediate_request_id,
                "initiative_id": initiative_id,
                "action": "archive",
                "requested": 1,
                "succeeded": 1,
                "skipped": 0,
                "failed": 0,
                "results": [{ "sessionId": "hub-wp-wait-1", "status": "succeeded" }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["accepted"], false);

    // 2) wait_ms > 0 holds the HTTP response until the bridge receipt arrives
    // on POST /api/dsh-sessions/cleanup-result.
    let http_clone = http.clone();
    let cleanup_path_clone = cleanup_path.clone();
    let waiting = tokio::spawn(async move {
        http_clone
            .post(
                &cleanup_path_clone,
                Some(json!({ "action": "archive", "wait_ms": 5000 })),
            )
            .await
    });
    let (event_name, payload) = stream.next_named_event(Duration::from_secs(2)).await;
    assert_eq!(event_name, "dsh_sessions_cleanup");
    let request_id = payload["request_id"]
        .as_str()
        .expect("request_id")
        .to_owned();
    assert!(
        request_id.starts_with("dsh-cleanup-"),
        "unexpected request_id: {request_id}"
    );
    assert_eq!(payload["action"], "archive");
    assert_eq!(payload["initiative_code"], initiative["code"]);
    let receipt = json!({
        "request_id": request_id,
        "initiative_id": initiative_id,
        "action": "archive",
        "requested": 2,
        "succeeded": 1,
        "skipped": 0,
        "failed": 1,
        "results": [
            { "sessionId": "hub-wp-wait-1", "status": "succeeded" },
            {
                "sessionId": "hub-wp-legacy",
                "status": "failed",
                "reason": "当前 DSH 未提供归档接口"
            }
        ],
    });
    let (status, ack) = http
        .post("/api/dsh-sessions/cleanup-result", Some(receipt))
        .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["accepted"], true);
    let (status, resolved) = timeout(Duration::from_secs(3), waiting)
        .await
        .expect("cleanup request must resolve once the receipt arrives")
        .expect("cleanup request task");
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["dispatched"], true);
    assert_eq!(resolved["completed"], true);
    assert_eq!(resolved["timed_out"], false);
    assert_eq!(resolved["initiative_id"], initiative_id);
    assert_eq!(resolved["action"], "archive");
    assert_eq!(resolved["session_count"], 1);
    assert_eq!(resolved["work_package_count"], 1);
    assert_eq!(resolved["requested"], 2);
    assert_eq!(resolved["succeeded"], 1);
    assert_eq!(resolved["skipped"], 0);
    assert_eq!(resolved["failed"], 1);
    assert_eq!(
        resolved["results"],
        json!([
            { "sessionId": "hub-wp-wait-1", "status": "succeeded" },
            {
                "sessionId": "hub-wp-legacy",
                "status": "failed",
                "reason": "当前 DSH 未提供归档接口"
            }
        ])
    );

    // 3) wait_ms > 0 without a receipt degrades to completed=false,
    // timed_out=true once the requested budget elapses.
    let started = std::time::Instant::now();
    let (status, timed_out) = http
        .post(
            &cleanup_path,
            Some(json!({ "action": "delete", "wait_ms": 150 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{timed_out}");
    assert_eq!(timed_out["dispatched"], true);
    assert_eq!(timed_out["completed"], false);
    assert_eq!(timed_out["timed_out"], true);
    assert_eq!(timed_out["action"], "delete");
    assert_eq!(timed_out["session_count"], 1);
    assert!(timed_out["requested"].is_null());
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "wait_ms=150 must really wait for a receipt, elapsed {:?}",
        started.elapsed()
    );

    // A late receipt for the timed-out request id is still accepted: false.
    let (event_name, payload) = stream.next_named_event(Duration::from_secs(2)).await;
    assert_eq!(event_name, "dsh_sessions_cleanup");
    assert_eq!(payload["action"], "delete");
    let late_request_id = payload["request_id"]
        .as_str()
        .expect("request_id")
        .to_owned();
    let (status, ack) = http
        .post(
            "/api/dsh-sessions/cleanup-result",
            Some(json!({
                "request_id": late_request_id,
                "initiative_id": initiative_id,
                "action": "delete",
                "requested": 1,
                "succeeded": 0,
                "skipped": 0,
                "failed": 1,
                "results": [{
                    "sessionId": "hub-wp-wait-1",
                    "status": "failed",
                    "reason": "timeout"
                }],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["accepted"], false);

    // An orphan receipt with no matching waiter also returns 200 accepted:false.
    let (status, ack) = http
        .post(
            "/api/dsh-sessions/cleanup-result",
            Some(json!({
                "request_id": "dsh-cleanup-unknown",
                "initiative_id": initiative_id,
                "action": "archive",
                "requested": 0,
                "succeeded": 0,
                "skipped": 0,
                "failed": 0,
                "results": [],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    assert_eq!(ack["accepted"], false);
}

fn routing_profiles_fixture() -> Value {
    json!([
        {
            "id": "pure-dsh",
            "name": "纯 DSH 闭环",
            "architect_harness": "dsh_desktop",
            "delivery_harnesses": ["dsh_desktop"]
        },
        {
            "id": "pure-pi",
            "name": "纯 Pi 闭环",
            "architect_harness": "pi_agent",
            "delivery_harnesses": ["pi_agent", "claude_code"]
        },
        {
            "id": "mixed",
            "name": "混合编队",
            "architect_harness": "codex_cli",
            "delivery_harnesses": ["dsh_desktop", "pi_agent", "dsh_desktop"]
        }
    ])
}

fn write_routing_profiles(server: &TestServer, profiles: Value) {
    let prefs_path = server
        .brain_dir()
        .parent()
        .expect("server temp root")
        .join("harness-prefs.json");
    std::fs::write(
        &prefs_path,
        serde_json::to_string_pretty(&json!({ "profiles": profiles })).expect("serialize prefs"),
    )
    .expect("write harness-prefs.json");
}

async fn create_routed_initiative(
    http: &TestHttp,
    repo_path: &str,
    code: &str,
    extra: Value,
    lock: bool,
) -> Value {
    let mut body = json!({
        "code": code,
        "title": format!("Routed initiative {code}"),
        "repo_path": repo_path,
        "base_branch": "main",
        "blueprint_markdown": "# Routing blueprint\n",
    });
    for (key, value) in extra.as_object().expect("extra body object") {
        body[key] = value.clone();
    }
    let (status, initiative) = http.post("/api/initiatives", Some(body)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "create routed initiative failed: {initiative}"
    );
    if !lock {
        return initiative;
    }
    let id = initiative["id"].as_i64().expect("initiative id");
    let (status, locked) = http
        .post(&format!("/api/initiatives/{id}/lock-blueprint"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "lock routed blueprint failed: {locked}");
    locked
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initiative_creation_snapshots_profile_by_id_or_name_and_validates() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    write_routing_profiles(&server, routing_profiles_fixture());

    // The fixture is really stored where the handlers resolve profiles from.
    let (status, profiles) = http.get("/api/harness/profiles").await;
    assert_eq!(status, StatusCode::OK, "{profiles}");
    let listed: Vec<&str> = profiles["profiles"]
        .as_array()
        .expect("profiles array")
        .iter()
        .map(|profile| profile["id"].as_str().expect("profile id"))
        .collect();
    assert_eq!(listed, vec!["pure-dsh", "pure-pi", "mixed"]);

    // By profile id.
    let by_id = create_routed_initiative(
        http,
        &repo_path,
        "REQ-SNAP-ID",
        json!({"profile_id": "pure-dsh"}),
        false,
    )
    .await;
    assert_eq!(by_id["profile_id"], json!("pure-dsh"));
    assert_eq!(by_id["profile_name"], json!("纯 DSH 闭环"));
    assert_eq!(by_id["architect_harness"], json!("dsh_desktop"));
    assert_eq!(by_id["delivery_harnesses"], json!(["dsh_desktop"]));
    let by_id_id = by_id["id"].as_i64().unwrap();
    let (status, fetched) = http.get(&format!("/api/initiatives/{by_id_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched, by_id);

    // By display name.
    let by_name = create_routed_initiative(
        http,
        &repo_path,
        "REQ-SNAP-NAME",
        json!({"profile_id": "纯 Pi 闭环"}),
        false,
    )
    .await;
    assert_eq!(by_name["profile_id"], json!("pure-pi"));
    assert_eq!(by_name["profile_name"], json!("纯 Pi 闭环"));
    assert_eq!(by_name["architect_harness"], json!("pi_agent"));
    assert_eq!(
        by_name["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );

    // Explicit delivery_harnesses overrides the profile list (deduplicated).
    let overridden = create_routed_initiative(
        http,
        &repo_path,
        "REQ-SNAP-OVERRIDE",
        json!({
            "profile_id": "mixed",
            "delivery_harnesses": ["pi_agent", "claude_code", "pi_agent"]
        }),
        false,
    )
    .await;
    assert_eq!(overridden["profile_id"], json!("mixed"));
    assert_eq!(overridden["profile_name"], json!("混合编队"));
    assert_eq!(overridden["architect_harness"], json!("codex_cli"));
    assert_eq!(
        overridden["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );

    // Legacy creation without profile fields leaves all four columns NULL.
    let legacy = create_routed_initiative(
        http,
        &repo_path,
        "REQ-SNAP-LEGACY",
        json!({}),
        false,
    )
    .await;
    for field in [
        "profile_id",
        "profile_name",
        "architect_harness",
        "delivery_harnesses",
    ] {
        assert!(
            legacy[field].is_null(),
            "{field} must stay NULL for legacy creates: {legacy}"
        );
    }

    // delivery_harnesses alone restricts claim without binding profile identity.
    let list_only = create_routed_initiative(
        http,
        &repo_path,
        "REQ-SNAP-LIST",
        json!({"delivery_harnesses": ["pi_agent"]}),
        false,
    )
    .await;
    assert!(list_only["profile_id"].is_null());
    assert!(list_only["profile_name"].is_null());
    assert!(list_only["architect_harness"].is_null());
    assert_eq!(list_only["delivery_harnesses"], json!(["pi_agent"]));

    // The list route exposes the routing snapshot as well.
    let (status, all) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    let listed_by_code = |code: &str| {
        all.as_array()
            .unwrap()
            .iter()
            .find(|item| item["code"] == code)
            .cloned()
            .unwrap_or_else(|| panic!("missing initiative {code}: {all}"))
    };
    assert_eq!(
        listed_by_code("REQ-SNAP-NAME")["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );
    assert!(listed_by_code("REQ-SNAP-LEGACY")["profile_id"].is_null());

    // The snapshot is durable even after the profile is edited/removed in prefs.
    write_routing_profiles(
        &server,
        json!([{
            "id": "pure-dsh",
            "name": "纯 DSH 闭环",
            "architect_harness": "dsh_desktop",
            "delivery_harnesses": ["dsh_desktop"]
        }]),
    );
    let (status, still) = http
        .get(&format!(
            "/api/initiatives/{}",
            by_name["id"].as_i64().unwrap()
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(still["profile_id"], json!("pure-pi"));
    assert_eq!(still["profile_name"], json!("纯 Pi 闭环"));
    assert_eq!(still["architect_harness"], json!("pi_agent"));
    assert_eq!(
        still["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );

    // Invalid request bodies are rejected with 400 validation_error and insert nothing.
    let (_, before) = http.get("/api/initiatives").await;
    let before_count = before.as_array().unwrap().len();
    let invalid_bodies = [
        ("unknown id", json!({"profile_id": "ghost"})),
        ("unknown name", json!({"profile_id": "不存在的编队"})),
        ("blank profile_id", json!({"profile_id": "   "})),
        ("unknown harness", json!({"delivery_harnesses": ["bogus_harness"]})),
        ("empty delivery list", json!({"delivery_harnesses": []})),
        (
            "empty override",
            json!({"profile_id": "pure-dsh", "delivery_harnesses": []}),
        ),
        (
            "unknown override harness",
            json!({"profile_id": "pure-dsh", "delivery_harnesses": ["bogus"]}),
        ),
    ];
    for (label, extra) in invalid_bodies {
        let mut body = json!({
            "title": "invalid routed initiative",
            "repo_path": repo_path,
            "base_branch": "main",
        });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, error) = http.post("/api/initiatives", Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {error}");
        assert_eq!(
            error["error"]["code"],
            json!("validation_error"),
            "{label}: {error}"
        );
    }
    let (_, after) = http.get("/api/initiatives").await;
    assert_eq!(
        after.as_array().unwrap().len(),
        before_count,
        "invalid creates must not insert rows"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn patch_initiative_updates_routing_snapshot_delivery_and_coexists_with_max_concurrency() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    write_routing_profiles(&server, routing_profiles_fixture());

    let initiative = create_routed_initiative(
        http,
        &repo_path,
        "REQ-PATCH-ROUTE",
        json!({}),
        true,
    )
    .await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let path = format!("/api/initiatives/{initiative_id}");
    assert!(initiative["profile_id"].is_null());
    assert_eq!(initiative["max_concurrency"], 3);

    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let mut stream = open_sse(http, &format!("/api/events?after_id={cursor}"), None).await;

    // 1) Bind a profile by id: snapshot all four routing fields and emit SSE.
    let (status, updated) = http
        .patch(&path, Some(json!({ "profile_id": "pure-dsh" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["profile_id"], json!("pure-dsh"));
    assert_eq!(updated["profile_name"], json!("纯 DSH 闭环"));
    assert_eq!(updated["architect_harness"], json!("dsh_desktop"));
    assert_eq!(updated["delivery_harnesses"], json!(["dsh_desktop"]));
    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], json!("initiative_routing_updated"));
    assert_eq!(event["initiative_id"], initiative_id);
    assert_eq!(event["payload"]["profile_id"], json!("pure-dsh"));
    assert_eq!(event["payload"]["profile_name"], json!("纯 DSH 闭环"));
    assert_eq!(event["payload"]["architect_harness"], json!("dsh_desktop"));
    assert_eq!(event["payload"]["delivery_harnesses"], json!(["dsh_desktop"]));
    assert!(event["payload"]["previous"]["profile_id"].is_null());
    assert!(event["payload"]["previous"]["delivery_harnesses"].is_null());

    // 2) Switch by display name.
    let (status, updated) = http
        .patch(&path, Some(json!({ "profile_id": "纯 Pi 闭环" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["profile_id"], json!("pure-pi"));
    assert_eq!(updated["profile_name"], json!("纯 Pi 闭环"));
    assert_eq!(updated["architect_harness"], json!("pi_agent"));
    assert_eq!(
        updated["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );
    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], json!("initiative_routing_updated"));
    assert_eq!(event["payload"]["profile_id"], json!("pure-pi"));
    assert_eq!(event["payload"]["previous"]["profile_id"], json!("pure-dsh"));
    assert_eq!(
        event["payload"]["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );

    // 3) delivery_harnesses alone replaces only the allow-list; profile identity stays.
    let (status, updated) = http
        .patch(
            &path,
            Some(json!({ "delivery_harnesses": ["dsh_desktop", "pi_agent", "dsh_desktop"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["profile_id"], json!("pure-pi"));
    assert_eq!(updated["profile_name"], json!("纯 Pi 闭环"));
    assert_eq!(updated["architect_harness"], json!("pi_agent"));
    assert_eq!(
        updated["delivery_harnesses"],
        json!(["dsh_desktop", "pi_agent"])
    );
    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], json!("initiative_routing_updated"));
    assert_eq!(
        event["payload"]["delivery_harnesses"],
        json!(["dsh_desktop", "pi_agent"])
    );
    assert_eq!(
        event["payload"]["previous"]["delivery_harnesses"],
        json!(["pi_agent", "claude_code"])
    );

    // 4) max_concurrency + profile switch + delivery override coexist in one PATCH.
    let (status, updated) = http
        .patch(
            &path,
            Some(json!({
                "max_concurrency": 5,
                "profile_id": "mixed",
                "delivery_harnesses": ["pi_agent"]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["max_concurrency"], 5);
    assert_eq!(updated["profile_id"], json!("mixed"));
    assert_eq!(updated["profile_name"], json!("混合编队"));
    assert_eq!(updated["architect_harness"], json!("codex_cli"));
    assert_eq!(updated["delivery_harnesses"], json!(["pi_agent"]));
    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], json!("initiative_concurrency_updated"));
    assert_eq!(event["payload"]["from"], json!(3));
    assert_eq!(event["payload"]["to"], json!(5));
    let event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(event["event_type"], json!("initiative_routing_updated"));
    assert_eq!(event["payload"]["profile_id"], json!("mixed"));
    assert_eq!(event["payload"]["profile_name"], json!("混合编队"));
    assert_eq!(event["payload"]["architect_harness"], json!("codex_cli"));
    assert_eq!(event["payload"]["delivery_harnesses"], json!(["pi_agent"]));
    assert_eq!(event["payload"]["previous"]["profile_id"], json!("pure-pi"));
    assert_eq!(
        event["payload"]["previous"]["delivery_harnesses"],
        json!(["dsh_desktop", "pi_agent"])
    );

    // Routing timeline contains the emitted events in order.
    let (status, timeline) = http.get(&format!("{path}/timeline")).await;
    assert_eq!(status, StatusCode::OK);
    let routing_events: Vec<&Value> = timeline
        .as_array()
        .expect("timeline array")
        .iter()
        .filter(|event| event["event_type"] == "initiative_routing_updated")
        .collect();
    assert_eq!(routing_events.len(), 4, "{timeline}");
    assert_eq!(
        routing_events.last().unwrap()["payload"]["delivery_harnesses"],
        json!(["pi_agent"])
    );
    drop(stream);

    // Invalid PATCH bodies are rejected and change nothing.
    let (_, before) = http.get(&path).await;
    let invalid_bodies = [
        json!({}),
        json!({"profile_id": "ghost"}),
        json!({"profile_id": ""}),
        json!({"delivery_harnesses": []}),
        json!({"delivery_harnesses": ["bogus_harness"]}),
        json!({"max_concurrency": 0, "profile_id": "pure-dsh"}),
        json!({"max_concurrency": 7, "profile_id": "ghost"}),
    ];
    for invalid in invalid_bodies {
        let (status, error) = http.patch(&path, Some(invalid.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {error}");
    }
    let (status, after) = http.get(&path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after, before, "invalid PATCHes must not partially mutate");

    // Allowed on PAUSED, rejected on COMPLETED.
    let (status, _) = http.post(&format!("{path}/pause"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, paused_update) = http
        .patch(&path, Some(json!({"profile_id": "pure-dsh"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{paused_update}");
    assert_eq!(paused_update["profile_id"], json!("pure-dsh"));
    assert_eq!(paused_update["max_concurrency"], 5);
    let (status, _) = http.post(&format!("{path}/resume"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = http.post(&format!("{path}/complete"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, err) = http
        .patch(&path, Some(json!({"delivery_harnesses": ["pi_agent"]})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_hard_routing_rejects_foreign_or_anonymous_seats_with_403() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    write_routing_profiles(&server, routing_profiles_fixture());

    let initiative = create_routed_initiative(
        http,
        &repo_path,
        "REQ-ROUTE-403",
        json!({"profile_id": "pure-dsh", "max_concurrency": 1}),
        true,
    )
    .await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    assert_eq!(initiative["delivery_harnesses"], json!(["dsh_desktop"]));

    let forbidden_pkg = add_work_package(http, initiative_id, "ROUTE-FORBID-PI").await;
    let forbidden_id = forbidden_pkg["id"].as_i64().unwrap();
    for (label, body) in [
        ("foreign harness", Some(json!({"harness": "pi_agent"}))),
        ("unknown harness", Some(json!({"harness": "antigravity"}))),
        ("anonymous empty body", None),
        ("anonymous null harness", Some(json!({"harness": null}))),
        ("anonymous blank harness", Some(json!({"harness": "   "}))),
    ] {
        let (status, rejected) = http
            .post(&format!("/api/work-packages/{forbidden_id}/claim"), body)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {rejected}");
        assert_eq!(
            rejected["error"]["code"],
            json!("forbidden"),
            "{label}: {rejected}"
        );
        let message = rejected["error"]["message"].as_str().expect("message");
        assert!(message.contains("REQ-ROUTE-403"), "{label}: {message}");
        let (status, fetched) = http.get(&format!("/api/work-packages/{forbidden_id}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fetched["status"], json!("READY_FOR_DEV"), "{label}: {fetched}");
        assert!(fetched["claimed_harness"].is_null(), "{label}: {fetched}");
        assert!(fetched["worktree_path"].is_null(), "{label}: {fetched}");
        assert!(fetched["branch_name"].is_null(), "{label}: {fetched}");
    }
    let (_, events) = http
        .get(&format!("/api/work-packages/{forbidden_id}/timeline"))
        .await;
    assert!(
        !events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event_type"] == "work_package_claimed"),
        "rejected claims must not record work_package_claimed: {events}"
    );

    // Rejected claims did not consume the single slot: the allowed seat can claim.
    let (status, claimed) = http
        .post(
            &format!("/api/work-packages/{forbidden_id}/claim"),
            Some(json!({"harness": "  dsh_desktop "})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["status"], json!("IN_DEV"));
    assert_eq!(claimed["claimed_harness"], json!("dsh_desktop"));
    assert!(claimed["worktree_path"].is_string());

    // Switching the bound profile changes which harnesses may claim.
    let switch_init = create_routed_initiative(
        http,
        &repo_path,
        "REQ-ROUTE-SWITCH",
        json!({"profile_id": "pure-pi"}),
        true,
    )
    .await;
    let switch_id = switch_init["id"].as_i64().unwrap();
    let switch_pkg = add_work_package(http, switch_id, "ROUTE-SWITCH-PKG").await;
    let switch_pkg_id = switch_pkg["id"].as_i64().unwrap();
    let (status, rejected) = http
        .post(
            &format!("/api/work-packages/{switch_pkg_id}/claim"),
            Some(json!({"harness": "dsh_desktop"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{rejected}");
    let (status, switched) = http
        .patch(
            &format!("/api/initiatives/{switch_id}"),
            Some(json!({"profile_id": "纯 DSH 闭环"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{switched}");
    assert_eq!(switched["profile_id"], json!("pure-dsh"));
    assert_eq!(switched["delivery_harnesses"], json!(["dsh_desktop"]));
    let (status, rejected) = http
        .post(
            &format!("/api/work-packages/{switch_pkg_id}/claim"),
            Some(json!({"harness": "pi_agent"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{rejected}");
    let (status, claimed) = http
        .post(
            &format!("/api/work-packages/{switch_pkg_id}/claim"),
            Some(json!({"harness": "dsh_desktop"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["claimed_harness"], json!("dsh_desktop"));

    // PATCHing delivery_harnesses alone changes the allow-list without a profile switch.
    let list_init = create_routed_initiative(
        http,
        &repo_path,
        "REQ-ROUTE-LIST",
        json!({"profile_id": "pure-dsh"}),
        true,
    )
    .await;
    let list_id = list_init["id"].as_i64().unwrap();
    let list_pkg = add_work_package(http, list_id, "ROUTE-LIST-PKG").await;
    let list_pkg_id = list_pkg["id"].as_i64().unwrap();
    let (status, rejected) = http
        .post(
            &format!("/api/work-packages/{list_pkg_id}/claim"),
            Some(json!({"harness": "pi_agent"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{rejected}");
    let (status, updated) = http
        .patch(
            &format!("/api/initiatives/{list_id}"),
            Some(json!({"delivery_harnesses": ["pi_agent"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["profile_id"], json!("pure-dsh"));
    assert_eq!(updated["delivery_harnesses"], json!(["pi_agent"]));
    let (status, claimed) = http
        .post(
            &format!("/api/work-packages/{list_pkg_id}/claim"),
            Some(json!({"harness": "pi_agent"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["claimed_harness"], json!("pi_agent"));

    // Legacy initiative without a snapshot (NULL) stays unrestricted: anonymous claim works.
    let legacy = create_locked_initiative(http, &repo_path).await;
    let legacy_id = legacy["id"].as_i64().unwrap();
    assert!(legacy["delivery_harnesses"].is_null());
    let legacy_pkg = add_work_package(http, legacy_id, "ROUTE-LEGACY-PKG").await;
    let legacy_pkg_id = legacy_pkg["id"].as_i64().unwrap();
    let (status, claimed) = http
        .post(&format!("/api/work-packages/{legacy_pkg_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["status"], json!("IN_DEV"));
    assert!(claimed["claimed_harness"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completed_initiative_probes_real_git_main_merge_status() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    // 1. Create ACTIVE initiative and verify main_merge_status is omitted.
    let (status, created) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-MERGE-PROBE",
                "title": "Main merge probe",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# merge probe\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let initiative_id = created["id"].as_i64().unwrap();
    let integration_branch = created["integration_branch"].as_str().unwrap().to_owned();
    assert!(created.get("main_merge_status").is_none());

    let (status, list_active) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        list_active
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == initiative_id)
            .unwrap()
            .get("main_merge_status")
            .is_none()
    );
    let (status, detail_active) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(detail_active.get("main_merge_status").is_none());

    // Create hub/REQ-MERGE-PROBE with an unmerged commit.
    repo.git(&repo.repo, &["checkout", "-b", &integration_branch]);
    repo.write_file(&repo.repo, "feature.txt", "pending merge\n");
    repo.commit_all(&repo.repo, "feat: add pending file");
    repo.git(&repo.repo, &["checkout", "main"]);

    // 2. Complete initiative -> pending across complete, list, and detail.
    let (status, completed) = http
        .post(&format!("/api/initiatives/{initiative_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    assert_eq!(completed["status"], "COMPLETED");
    assert_eq!(completed["main_merge_status"], "pending");

    let (status, list_pending) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list_pending
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == initiative_id)
            .unwrap()["main_merge_status"],
        "pending"
    );
    let (status, detail_pending) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail_pending["main_merge_status"], "pending");

    // 3. Merge integration branch into main -> merged.
    repo.git(
        &repo.repo,
        &[
            "merge",
            "--no-ff",
            &integration_branch,
            "-m",
            &format!("Merge branch '{integration_branch}' into main"),
        ],
    );
    let (status, list_merged) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list_merged
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == initiative_id)
            .unwrap()["main_merge_status"],
        "merged"
    );
    let (status, detail_merged) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail_merged["main_merge_status"], "merged");

    // 4. Delete integration branch after merge -> still merged via merge commit log.
    repo.git(&repo.repo, &["branch", "-d", &integration_branch]);
    let (status, list_deleted) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list_deleted
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == initiative_id)
            .unwrap()["main_merge_status"],
        "merged"
    );
    let (status, detail_deleted) = http.get(&format!("/api/initiatives/{initiative_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail_deleted["main_merge_status"], "merged");

    // 5. Missing repo path after completion -> unknown without failing HTTP 200.
    let gone_repo = GitRepo::new();
    let gone_path = gone_repo.repo.to_string_lossy().into_owned();
    let (status, gone_created) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-MERGE-GONE",
                "title": "Gone repo probe",
                "repo_path": gone_path,
                "base_branch": "main",
                "blueprint_markdown": "# gone\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{gone_created}");
    let gone_id = gone_created["id"].as_i64().unwrap();
    let (status, gone_done) = http
        .post(&format!("/api/initiatives/{gone_id}/complete"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{gone_done}");
    drop(gone_repo);

    let (status, list_gone) = http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        list_gone
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == gone_id)
            .unwrap()["main_merge_status"],
        "unknown"
    );
    let (status, detail_gone) = http.get(&format!("/api/initiatives/{gone_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail_gone["main_merge_status"], "unknown");
}
