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
        6,
        "all six client kinds must always be present"
    );
    for kind in kinds {
        assert_eq!(empty.get(kind), Some(&json!(0)), "{kind} must start at 0");
    }

    // Known kinds, mixed-case spelling, an unknown value and a missing value.
    let bridge = open_sse(http, "/api/events?client=dsh_bridge", None).await;
    let dashboard = open_sse(http, "/api/events?client=Dashboard", None).await;
    let panel = open_sse(http, "/api/events?client=panel", None).await;
    let wait = open_sse(http, "/api/events?client=wait", None).await;
    let desktop = open_sse(http, "/api/events?client=desktop", None).await;
    let unknown = open_sse(http, "/api/events?client=carrier-pigeon", None).await;
    let missing = open_sse(http, "/api/events", None).await;

    let (status, connected) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        connected["sse_subscribers"], 7,
        "total must stay compatible"
    );
    let by_client = connected["sse_subscribers_by_client"]
        .as_object()
        .expect("by-client counts while connected");
    assert_eq!(by_client.len(), 6);
    assert_eq!(by_client["dsh_bridge"], 1);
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
        7
    );
    assert_eq!(
        connected["sse_subscribers"].as_u64(),
        Some(
            by_client
                .values()
                .map(|count| count.as_u64().unwrap())
                .sum::<u64>()
        ),
        "sse_subscribers must equal the sum of the six client kinds: {connected}"
    );

    drop(bridge);
    drop(unknown);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, partial) = http.get("/api/status").await;
        assert_eq!(status, StatusCode::OK);
        if partial["sse_subscribers"] == 5
            && partial["sse_subscribers_by_client"]["dsh_bridge"] == 0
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
                "sse_subscribers must equal the sum of the six client kinds: {partial}"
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, after) = http.get("/api/status").await;
        assert_eq!(status, StatusCode::OK);
        let counts = after["sse_subscribers_by_client"]
            .as_object()
            .expect("by-client counts after disconnect");
        if after["sse_subscribers"] == 0
            && counts.len() == 6
            && counts.values().all(|count| count == 0)
        {
            let after_sum = counts
                .values()
                .map(|count| count.as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(
                after["sse_subscribers"].as_u64(),
                Some(after_sum),
                "sse_subscribers must equal the sum of the six client kinds: {after}"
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
