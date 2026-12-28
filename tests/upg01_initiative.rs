mod common;
mod support;

use std::fs;

use agent_hub::*;
use common::*;
use reqwest::StatusCode;
use serde_json::json;
use support::{GitRepo, TestServer};

#[test]
fn create_initiative_preflights_repo_path_is_an_existing_directory() {
    let mut t = TestHub::new();
    let missing = t
        .path
        .parent()
        .expect("temp dir")
        .join("repository-that-does-not-exist");

    let mut request = initiative_request();
    request.repo_path = missing.to_string_lossy().into_owned();
    let error = t.create_initiative(request).unwrap_err();
    assert!(
        matches!(&error, HubError::Validation(message) if message.contains("repo_path") && message.contains("existing directory")),
        "unexpected error: {error}"
    );

    let mut request = initiative_request();
    request.repo_path = t.path.to_string_lossy().into_owned();
    let error = t.create_initiative(request).unwrap_err();
    assert!(
        matches!(&error, HubError::Validation(message) if message.contains("repo_path")),
        "a regular file is not a directory: {error}"
    );
    assert!(
        t.list_initiatives().unwrap().is_empty(),
        "failed preflight must not persist an initiative"
    );

    let existing_dir = t.path.parent().unwrap().to_path_buf();
    let mut request = initiative_request();
    request.repo_path = existing_dir.to_string_lossy().into_owned();
    let created = t.create_initiative(request).expect("valid directory");
    assert_eq!(created.repo_path, existing_dir.to_string_lossy());
    assert_eq!(created.status, InitiativeStatus::Active);
    assert_eq!(t.list_initiatives().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initiative_http_api_rejects_missing_or_file_repo_paths_before_insert() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let scratch = tempfile::tempdir().expect("tempdir");
    let missing = scratch.path().join("no-such-repository");
    let regular_file = scratch.path().join("not-a-directory.txt");
    fs::write(&regular_file, "file").expect("write regular file");

    for (attempt, bad_path) in [&missing, &regular_file].into_iter().enumerate() {
        let (status, body) = http
            .post(
                "/api/initiatives",
                Some(json!({
                    "code": format!("REQ-BAD-{}", attempt + 1),
                    "title": "非法仓库目录",
                    "repo_path": bad_path.to_string_lossy(),
                    "base_branch": "main",
                    "blueprint_markdown": "# 不应创建\n",
                })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], json!("validation_error"), "{body}");
        let message = body["error"]["message"].as_str().expect("message");
        assert!(message.contains("repo_path"), "{message}");
    }
    let (_, empty) = http.get("/api/initiatives").await;
    assert_eq!(empty, json!([]), "rejected requests must not insert rows");

    let (status, created) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-VALID-REPO",
                "title": "合法仓库目录",
                "repo_path": repo.repo.to_string_lossy(),
                "base_branch": "main",
                "blueprint_markdown": "# 合法仓库\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["code"], json!("REQ-VALID-REPO"));
}
