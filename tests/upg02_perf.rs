mod support;

use std::io::Read;
use std::time::{Duration, Instant};

use agent_hub::*;
use flate2::read::GzDecoder;
use reqwest::{Client, StatusCode};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};
use support::*;
use tokio::time::{sleep, timeout};

// Windows spawns several short-lived git processes per claim; the previous
// 4s/2.5s windows left almost no headroom on loaded machines and made the
// "claim is not serialized behind verify" assertion flaky. Keep the slow
// verify comfortably longer than the claim budget so a genuinely blocked
// claim still fails deterministically.
#[cfg(windows)]
const LONG_VERIFY_CMD: &str = "node -e \"setTimeout(() => process.exit(0), 8000)\"";
#[cfg(not(windows))]
const LONG_VERIFY_CMD: &str = "sleep 8";

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .build()
        .expect("build HTTP client")
}

fn header(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

fn sha256_etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut etag = String::from("\"");
    for byte in digest {
        etag.push_str(&format!("{byte:02x}"));
    }
    etag.push('"');
    etag
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_assets_precompress_with_sha256_etag_and_304() {
    let server = TestServer::start().await;
    let client = client();
    let asset_url = server.http.url("/assets/app.js");

    let identity = client
        .get(&asset_url)
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .expect("identity asset");
    assert_eq!(identity.status(), StatusCode::OK);
    assert!(header(&identity, "content-encoding").is_empty());
    assert_eq!(header(&identity, "cache-control"), "no-cache");
    assert!(
        header(&identity, "vary")
            .to_ascii_lowercase()
            .contains("accept-encoding")
    );
    let raw_etag = header(&identity, "etag");
    let raw = identity.bytes().await.expect("raw bytes").to_vec();
    assert_eq!(raw_etag, sha256_etag(&raw), "ETag must be the raw SHA-256");

    let gzip_response = client
        .get(&asset_url)
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .expect("gzip asset");
    assert_eq!(gzip_response.status(), StatusCode::OK);
    assert_eq!(header(&gzip_response, "content-encoding"), "gzip");
    assert_eq!(
        header(&gzip_response, "content-type"),
        "text/javascript; charset=utf-8"
    );
    let gzip_etag = header(&gzip_response, "etag");
    assert_ne!(
        gzip_etag, raw_etag,
        "encoding variant needs a distinct strong ETag"
    );
    let compressed = gzip_response.bytes().await.expect("gzip bytes").to_vec();
    assert!(compressed.len() < raw.len(), "gzip should reduce the asset");
    let mut gzip_decoded = Vec::new();
    GzDecoder::new(&compressed[..])
        .read_to_end(&mut gzip_decoded)
        .expect("valid gzip stream");
    assert_eq!(gzip_decoded, raw);

    let brotli_response = client
        .get(&asset_url)
        .header("Accept-Encoding", "gzip, br")
        .send()
        .await
        .expect("brotli asset");
    assert_eq!(brotli_response.status(), StatusCode::OK);
    assert_eq!(header(&brotli_response, "content-encoding"), "br");
    let brotli_etag = header(&brotli_response, "etag");
    assert_ne!(brotli_etag, raw_etag);
    assert_ne!(brotli_etag, gzip_etag);
    let compressed = brotli_response
        .bytes()
        .await
        .expect("brotli bytes")
        .to_vec();
    assert!(
        compressed.len() < raw.len(),
        "brotli should reduce the asset"
    );
    let mut brotli_decoded = Vec::new();
    brotli::Decompressor::new(&compressed[..], 8192)
        .read_to_end(&mut brotli_decoded)
        .expect("valid brotli stream");
    assert_eq!(brotli_decoded, raw);

    let not_modified = client
        .get(&asset_url)
        .header("Accept-Encoding", "gzip")
        .header("If-None-Match", &gzip_etag)
        .send()
        .await
        .expect("conditional gzip request");
    assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(header(&not_modified, "etag"), gzip_etag);
    assert!(not_modified.bytes().await.expect("304 body").is_empty());

    let weak_match = client
        .get(&asset_url)
        .header("If-None-Match", format!("W/{brotli_etag}"))
        .header("Accept-Encoding", "br")
        .send()
        .await
        .expect("weak conditional request");
    assert_eq!(weak_match.status(), StatusCode::NOT_MODIFIED);

    let stale = client
        .get(&asset_url)
        .header("If-None-Match", "\"stale\"")
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .expect("stale conditional request");
    assert_eq!(stale.status(), StatusCode::OK);

    let root = client
        .get(server.http.url("/"))
        .header("Accept-Encoding", "br")
        .send()
        .await
        .expect("brotli root");
    assert_eq!(header(&root, "content-encoding"), "br");
    let mut root_html = String::new();
    brotli::Decompressor::new(&root.bytes().await.expect("root bytes")[..], 8192)
        .read_to_string(&mut root_html)
        .expect("root brotli decode");
    assert!(root_html.starts_with("<!doctype html>"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_responses_are_compressed_with_gzip_and_brotli() {
    let server = TestServer::start().await;
    let client = client();

    for (encoding, expected) in [("gzip", "gzip"), ("br", "br")] {
        let response = client
            .get(server.http.url("/api/status"))
            .header("Accept-Encoding", encoding)
            .send()
            .await
            .expect("compressed API response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header(&response, "content-encoding"), expected);
        let compressed = response.bytes().await.expect("compressed API bytes");
        let mut decoded = Vec::new();
        match encoding {
            "gzip" => GzDecoder::new(&compressed[..])
                .read_to_end(&mut decoded)
                .expect("gzip API decode"),
            _ => brotli::Decompressor::new(&compressed[..], 8192)
                .read_to_end(&mut decoded)
                .expect("brotli API decode"),
        };
        let value: serde_json::Value =
            serde_json::from_slice(&decoded).expect("decompressed API JSON");
        assert_eq!(value["storage"]["schema_version"], 7);
        assert_eq!(value["initiatives"]["total"], 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initiatives_list_omits_blueprint_by_default_and_honours_include() {
    let server = TestServer::start().await;
    let directory = tempfile::tempdir().expect("tempdir");
    let blueprint = "# Large blueprint\n".to_owned() + &"body ".repeat(512);
    let (status, created) = server
        .http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-LIST-BLUEPRINT",
                "title": "Blueprint payload test",
                "repo_path": directory.path().to_string_lossy(),
                "base_branch": "main",
                "blueprint_markdown": blueprint,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let initiative_id = created["id"].as_i64().expect("initiative id");
    assert_eq!(created["blueprint_markdown"], blueprint);

    let (status, listed) = server.http.get("/api/initiatives").await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let item = &listed.as_array().expect("list")[0];
    assert!(
        item.get("blueprint_markdown").is_none(),
        "list must omit the key, not send an empty placeholder: {item}"
    );
    assert_eq!(item["code"], "REQ-LIST-BLUEPRINT");
    assert_eq!(item["blueprint_version"], 1);

    let (status, included) = server.http.get("/api/initiatives?include=blueprint").await;
    assert_eq!(status, StatusCode::OK, "{included}");
    assert_eq!(included[0]["blueprint_markdown"], blueprint);

    let (status, single) = server
        .http
        .get(&format!("/api/initiatives/{initiative_id}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{single}");
    assert_eq!(single["blueprint_markdown"], blueprint);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timelines_support_newest_n_and_before_id_pagination() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = server.http.clone();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [
                    {"code": "PAGE-1", "title": "page one"},
                    {"code": "PAGE-2", "title": "page two"},
                    {"code": "PAGE-3", "title": "page three"},
                    {"code": "PAGE-4", "title": "page four"},
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let package_id = packages[0]["id"].as_i64().expect("package id");

    let base = format!("/api/initiatives/{initiative_id}/timeline");
    let (status, full) = http.get(&base).await;
    assert_eq!(status, StatusCode::OK, "{full}");
    let full = full.as_array().expect("full timeline");
    assert!(full.len() >= 9, "fixture timeline: {full:?}");
    let ids: Vec<i64> = full
        .iter()
        .map(|event| event["id"].as_i64().unwrap())
        .collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));

    let (status, newest) = http.get(&format!("{base}?limit=3")).await;
    assert_eq!(status, StatusCode::OK, "{newest}");
    let newest = newest.as_array().expect("newest page");
    assert_eq!(newest.len(), 3);
    let newest_ids: Vec<i64> = newest
        .iter()
        .map(|event| event["id"].as_i64().unwrap())
        .collect();
    assert_eq!(newest_ids, ids[ids.len() - 3..]);
    assert!(newest.iter().all(|event| event["payload"].is_object()));

    let cursor = newest[0]["id"].as_i64().expect("first newest id");
    let (status, older) = http
        .get(&format!("{base}?limit=2&before_id={cursor}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{older}");
    let older_ids: Vec<i64> = older
        .as_array()
        .expect("older page")
        .iter()
        .map(|event| event["id"].as_i64().unwrap())
        .collect();
    let cursor_position = ids.iter().position(|id| *id == cursor).unwrap();
    assert_eq!(older_ids, ids[cursor_position - 2..cursor_position]);
    assert!(older_ids.iter().all(|id| *id < cursor));

    let (status, before_first) = http.get(&format!("{base}?before_id={}", ids[0])).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before_first, json!([]));

    let package_base = format!("/api/work-packages/{package_id}/timeline");
    let (status, package_full) = http.get(&package_base).await;
    assert_eq!(status, StatusCode::OK, "{package_full}");
    let package_full = package_full.as_array().expect("package timeline");
    assert!(package_full.len() >= 2);
    let (status, package_last) = http.get(&format!("{package_base}?limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{package_last}");
    assert_eq!(package_last.as_array().unwrap().len(), 1);
    assert_eq!(package_last[0]["id"], package_full.last().unwrap()["id"]);
    let cursor = package_last[0]["id"].as_i64().unwrap();
    let (status, package_before) = http
        .get(&format!("{package_base}?before_id={cursor}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        package_before.as_array().unwrap().last().unwrap()["id"],
        package_full[package_full.len() - 2]["id"]
    );
    assert!(
        package_before
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["id"].as_i64().unwrap() < cursor)
    );

    for query in [
        "limit=0",
        "limit=-1",
        "limit=abc",
        "before_id=-1",
        "before_id=abc",
    ] {
        let (status, body) = http.get(&format!("{base}?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        let (status, body) = http.get(&format!("{package_base}?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
    }
}

#[test]
fn v4_migration_is_replay_safe_and_adds_performance_schema_objects() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("migration.sqlite3");
    let hub = Hub::open(&path, HubConfig::default()).expect("open v4 database");
    assert_eq!(hub.storage_info().unwrap().schema_version, 7);
    drop(hub);

    let conn = Connection::open(&path).expect("raw connection");
    let objects: Vec<String> = {
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('index', 'table', 'trigger')")
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    };
    for expected in [
        "idx_decisions_status",
        "idx_initiatives_status",
        "idx_work_packages_status",
        "code_sequences",
        "trg_work_packages_code_sequence",
    ] {
        assert!(
            objects.iter().any(|name| name == expected),
            "missing {expected}: {objects:?}"
        );
    }
    conn.execute_batch(
        "DROP INDEX idx_decisions_status;
         DROP INDEX idx_initiatives_status;
         DROP INDEX idx_work_packages_status;
         DROP TABLE code_sequences;
         DELETE FROM schema_migrations WHERE version = 4;",
    )
    .expect("simulate interrupted v4 deploy");
    drop(conn);

    let reopened = Hub::open(&path, HubConfig::default()).expect("replay v4 migration");
    assert_eq!(reopened.storage_info().unwrap().schema_version, 7);
    let conn = Connection::open(&path).unwrap();
    for index in [
        "idx_decisions_status",
        "idx_initiatives_status",
        "idx_work_packages_status",
    ] {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                rusqlite::params![index],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "{index} should be recreated");
    }
    let table_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'code_sequences'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table_count, 1);
}

#[test]
fn code_sequences_advance_and_resynchronise_after_manual_inserts() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("sequences.sqlite3");
    let mut hub = Hub::open(&path, HubConfig::default()).expect("open hub");
    let initiative = hub
        .create_initiative(NewInitiative::new(
            "sequence fixture",
            directory.path().to_string_lossy(),
            "main",
            "# sequence fixture",
        ))
        .expect("auto-coded initiative");
    assert_eq!(initiative.code, "REQ-001");
    hub.lock_blueprint(initiative.id).unwrap();
    let mut codes = Vec::new();
    for title in ["one", "two", "three"] {
        let package = hub
            .create_work_packages(initiative.id, vec![NewWorkPackage::new(title)])
            .unwrap()
            .remove(0);
        codes.push(package.code);
    }
    assert_eq!(codes, ["WP-001", "WP-002", "WP-003"]);

    let manual_insert = |conn: &Connection, code: &str| {
        conn.execute(
            "INSERT INTO work_packages
                (code, initiative_id, title, description, scope, non_goals, status, created_at, updated_at)
             VALUES (?1, ?2, 'manual', '', '', '', 'DRAFT', 0, 0)",
            rusqlite::params![code, initiative.id],
        )
        .expect("manual package insert");
    };
    {
        let conn = Connection::open(&path).unwrap();
        manual_insert(&conn, "WP-099");
        let next: i64 = conn
            .query_row(
                "SELECT next_value FROM code_sequences WHERE name = 'work_packages:WP'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next, 100, "INSERT trigger must sync manual WP-099");

        // If the sequence row disappears, the allocator falls back to a scan
        // and re-seeds it from the highest existing numeric suffix.
        conn.execute(
            "DELETE FROM code_sequences WHERE name = 'work_packages:WP'",
            [],
        )
        .unwrap();
        manual_insert(&conn, "WP-250");
    }
    let after_manual = hub
        .create_work_packages(initiative.id, vec![NewWorkPackage::new("after manual")])
        .unwrap()
        .remove(0);
    assert_eq!(after_manual.code, "WP-251");

    let conn = Connection::open(&path).unwrap();
    let next: i64 = conn
        .query_row(
            "SELECT next_value FROM code_sequences WHERE name = 'work_packages:WP'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(next, 252);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_verify_releases_repo_lock_so_another_package_can_claim() {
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
                "work_packages": [
                    {
                        "code": "SLOW-HOLDER",
                        "title": "holds verify",
                        "verify_cmd": LONG_VERIFY_CMD,
                    },
                    {
                        "code": "FAST-CLAIM",
                        "title": "claims while verify runs",
                    },
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let slow_package = packages[0].clone();
    let fast_package = packages[1].clone();
    let slow_id = slow_package["id"].as_i64().unwrap();
    let _claimed_slow = claim_and_commit(&http, &repo, &slow_package).await;

    let submit_http = http.clone();
    let submit_task = tokio::spawn(async move {
        submit_http
            .post(
                &format!("/api/work-packages/{slow_id}/submit"),
                Some(json!({"summary": "slow verify while another package claims"})),
            )
            .await
    });
    sleep(Duration::from_millis(250)).await;
    assert!(
        !submit_task.is_finished(),
        "fixture verify_cmd should still be running"
    );

    let claim_started = Instant::now();
    let (status, fast_claimed) = timeout(
        Duration::from_millis(5000),
        http.post(
            &format!(
                "/api/work-packages/{}/claim",
                fast_package["id"].as_i64().unwrap()
            ),
            None,
        ),
    )
    .await
    .expect("claim of another package must not wait for the 8s verify_cmd");
    assert_eq!(status, StatusCode::OK, "{fast_claimed}");
    assert_eq!(fast_claimed["status"], "IN_DEV");
    assert!(
        claim_started.elapsed() < Duration::from_millis(5000),
        "claim was blocked by verify for {:?}",
        claim_started.elapsed()
    );
    assert!(
        !submit_task.is_finished(),
        "claim must finish while the slow verify_cmd is still running"
    );

    let (submit_status, submit_body) = timeout(Duration::from_secs(20), submit_task)
        .await
        .expect("submit finishes after verify")
        .expect("join submit task");
    assert_eq!(submit_status, StatusCode::OK, "{submit_body}");
    assert_eq!(submit_body["status"], "IN_REVIEW", "{submit_body}");
}
