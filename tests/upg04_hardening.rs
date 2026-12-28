mod support;

use std::time::Duration;

use reqwest::StatusCode;
use serde_json::json;
use support::*;
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_without_cursor_replays_latest_50_while_explicit_cursor_is_unbounded() {
    let repo = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.path().to_string_lossy().into_owned();

    for index in 0..55 {
        let (status, created) = http
            .post(
                "/api/initiatives",
                Some(json!({
                    "title": format!("Replay cap fixture {index}"),
                    "repo_path": repo_path,
                    "base_branch": "main",
                    "blueprint_markdown": "# replay cap\n",
                })),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "create initiative {index}: {created}"
        );
    }
    let (status, snapshot) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    let latest = snapshot["latest_event_id"]
        .as_i64()
        .expect("latest event id");
    assert_eq!(latest, 55, "fixture must have exactly 55 timeline events");

    let mut default_stream = open_sse(http, "/api/events", None).await;
    let mut default_ids = Vec::with_capacity(50);
    for _ in 0..50 {
        let event = default_stream.next_event(Duration::from_secs(3)).await;
        default_ids.push(event["id"].as_i64().expect("event id"));
    }
    assert_eq!(
        default_ids,
        ((latest - 49)..=latest).collect::<Vec<_>>(),
        "no-cursor reconnect must replay only the newest 50 events in ascending order"
    );
    let extra = timeout(
        Duration::from_millis(250),
        default_stream.next_event(Duration::from_secs(1)),
    )
    .await;
    assert!(
        extra.is_err(),
        "no-cursor replay must not drain history beyond the newest 50 events"
    );
    drop(default_stream);

    let mut explicit_stream = open_sse(http, "/api/events?after_id=0", None).await;
    let mut explicit_ids = Vec::with_capacity(55);
    for _ in 0..55 {
        let event = explicit_stream.next_event(Duration::from_secs(3)).await;
        explicit_ids.push(event["id"].as_i64().expect("event id"));
    }
    assert_eq!(
        explicit_ids,
        (1..=latest).collect::<Vec<_>>(),
        "an explicit cursor still receives the full missed backlog"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_collection_filters_by_status_and_returns_full_records() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = server.http.clone();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let first = add_work_package(&http, initiative_id, "SESS-1").await;
    let second = add_work_package(&http, initiative_id, "SESS-2").await;
    let first_id = first["id"].as_i64().expect("first work package id");
    let second_id = second["id"].as_i64().expect("second work package id");

    let (status, claimed) = http
        .post(&format!("/api/work-packages/{first_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let sessions_path = format!("/api/work-packages/{first_id}/sessions");
    for body in [
        json!({
            "action": "register",
            "harness": "dsh",
            "session_id": "active-lead",
            "seat": "lead",
            "token_used": 10,
        }),
        json!({
            "action": "register",
            "harness": "antigravity",
            "session_id": "active-architect",
            "seat": "architect",
            "token_used": 20,
        }),
    ] {
        let (status, registered) = http.post(&sessions_path, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{registered}");
    }
    let (status, rotated) = http
        .post(
            &sessions_path,
            Some(json!({"action": "rotate", "session_id": "active-lead"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rotated}");
    assert_eq!(rotated["status"], "ROTATED");

    let (status, registered) = http
        .post(
            &format!("/api/work-packages/{second_id}/sessions"),
            Some(json!({
                "action": "register",
                "harness": "dsh",
                "session_id": "second-package-lead",
                "seat": "lead",
                "token_used": 30,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{registered}");

    let (status, active) = http.get("/api/sessions?status=ACTIVE").await;
    assert_eq!(status, StatusCode::OK, "{active}");
    let active = active
        .as_array()
        .expect("session collection must be an array");
    assert_eq!(active.len(), 2, "{active:?}");
    assert_eq!(active[0]["session_id"], "active-architect");
    assert_eq!(active[0]["work_package_id"], first_id);
    assert_eq!(active[0]["status"], "ACTIVE");
    assert_eq!(active[0]["harness"], "antigravity");
    assert_eq!(active[0]["seat"], "architect");
    assert_eq!(active[0]["seq"], 2);
    assert_eq!(active[0]["token_used"], 20);
    assert!(active[0]["started_at"].is_i64());
    assert!(
        active[0]
            .get("ended_at")
            .is_some_and(serde_json::Value::is_null)
    );
    assert_eq!(active[1]["session_id"], "second-package-lead");
    assert_eq!(active[1]["work_package_id"], second_id);

    let (status, rotated_only) = http.get("/api/sessions?status=rotated").await;
    assert_eq!(status, StatusCode::OK, "{rotated_only}");
    let rotated_only = rotated_only.as_array().expect("rotated session array");
    assert_eq!(rotated_only.len(), 1);
    assert_eq!(rotated_only[0]["session_id"], "active-lead");
    assert_eq!(rotated_only[0]["status"], "ROTATED");

    let (status, all) = http.get("/api/sessions").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all.as_array().expect("all sessions").len(), 3);

    let (status, invalid) = http.get("/api/sessions?status=NOT_A_STATUS").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    assert_eq!(invalid["error"]["code"], "validation_error");
}
