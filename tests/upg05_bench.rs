//! WP-UPG-05 performance regression harness.
//!
//! The fixture mirrors the report-perf dataset shape documented in
//! `UPGRADE-TECH-PLAN.md` §一.B: 10 initiatives, 150 work packages, 3,000
//! timeline events and 50 decisions. Correctness/query-plan checks run with
//! `cargo test`; the timing harness is intentionally `#[ignore]` because it is
//! sensitive to machine load. Run it in release mode:
//!
//! `cargo test --release --test upg05_bench -- --ignored --nocapture --test-threads=1`

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_hub::server::{self, ServerOptions, SharedGitEngine};
use agent_hub::{Hub, HubConfig, LocalGitEngine, NewInitiative, NewWorkPackage};
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use rusqlite::{Connection, params};
use serde_json::json;
use support::*;
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};

const INITIATIVE_COUNT: usize = 10;
const PACKAGES_PER_INITIATIVE: usize = 15;
const TOTAL_PACKAGES: usize = INITIATIVE_COUNT * PACKAGES_PER_INITIATIVE;
const TIMELINE_TARGET: i64 = 3_000;
const DECISION_COUNT: usize = 50;

const WORK_PACKAGE_COLUMNS: &str = "id, code, initiative_id, title, description, scope, non_goals, \
    verify_cmd, is_high_risk, high_risk_released, status, paused_from, blocked_from, review_round, \
    gate_failures, conflict_retries, worktree_path, branch_name, last_heartbeat_at, created_at, updated_at";
const DECISION_COLUMNS: &str = "id, code, work_package_id, kind, background, options, \
    architect_advice, status, resolution_action, resolution_comment, created_at, resolved_at, \
    recommended_action";

fn seed_benchmark_database(path: &Path) -> std::path::PathBuf {
    let repo_root = path
        .parent()
        .expect("database parent")
        .join("benchmark-repo");
    std::fs::create_dir_all(&repo_root).expect("create benchmark repo dir");
    // ~6 KB blueprint so that `GET /api/initiatives` omission is measurable,
    // mirroring the report's 87.7% blueprint payload share.
    let blueprint = format!(
        "# 基准蓝图\n{}",
        "蓝图正文：基准工作包验收约束、接口契约与回归基线说明，重复以模拟真实蓝图规模。\n"
            .repeat(70)
    );

    let mut hub = Hub::open(path, HubConfig::default()).expect("open benchmark hub");
    let mut package_ids: Vec<(i64, i64)> = Vec::new();
    for initiative_index in 1..=INITIATIVE_COUNT {
        let mut new_initiative = NewInitiative::new(
            format!("基准需求单 {initiative_index:02}"),
            repo_root.to_string_lossy().into_owned(),
            "main",
            blueprint.clone(),
        );
        new_initiative.code = Some(format!("REQ-BENCH-{initiative_index:02}"));
        let initiative = hub
            .create_initiative(new_initiative)
            .expect("create benchmark initiative");
        let initiative = hub
            .lock_blueprint(initiative.id)
            .expect("lock benchmark blueprint");
        let mut inputs = Vec::with_capacity(PACKAGES_PER_INITIATIVE);
        for package_index in 1..=PACKAGES_PER_INITIATIVE {
            let code = format!("WP-BENCH-{initiative_index:02}-{package_index:02}");
            let mut package = NewWorkPackage::coded(
                code.clone(),
                format!("基准工作包 {initiative_index:02}-{package_index:02}"),
            );
            package.description =
                "模拟 report-perf.md 10/150/3000/50 数据集中的工作包。".to_owned();
            package.scope = "src/".to_owned();
            package.non_goals = "不触碰程序目录。".to_owned();
            if package_index > 1 {
                package.depends_on = vec![format!(
                    "WP-BENCH-{initiative_index:02}-{:02}",
                    package_index - 1
                )];
            }
            inputs.push(package);
        }
        let created = hub
            .create_work_packages(initiative.id, inputs)
            .expect("create benchmark packages");
        assert_eq!(created.len(), PACKAGES_PER_INITIATIVE);
        package_ids.extend(created.iter().map(|package| (package.id, initiative.id)));
    }
    assert_eq!(package_ids.len(), TOTAL_PACKAGES);
    drop(hub);

    let mut conn = Connection::open(path).expect("open raw benchmark database");
    conn.busy_timeout(Duration::from_secs(5))
        .expect("busy timeout");
    conn.pragma_update(None, "foreign_keys", "ON")
        .expect("foreign keys");
    let tx = conn.transaction().expect("benchmark seed transaction");

    let options_json = r#"["继续按当前方案推进","回退并补充证据","取消该工作包"]"#;
    let background =
        "基准数据集：模拟需要主人裁决的蓝图边界或执行异常，附带足够的背景描述用于真实响应体测量。"
            .repeat(4);
    let advice = "建议补充可验证依据后继续推进，不建议跳过审阅；若证据不足则取消该工作包。";
    for index in 0..DECISION_COUNT {
        let (work_package_id, _) = package_ids[index];
        let is_open = index < DECISION_COUNT / 2;
        let (status, resolution_action, resolution_comment, resolved_at) = if is_open {
            ("OPEN", None, None, None)
        } else {
            (
                "RESOLVED",
                Some(if index % 2 == 0 {
                    "DIRECTIVE"
                } else {
                    "ACCEPT_ADVICE"
                }),
                Some("已核对证据，按选定动作继续。"),
                Some(1_800_000_000_000_i64 + index as i64),
            )
        };
        tx.execute(
            "INSERT INTO decisions
                (code, work_package_id, kind, background, options, architect_advice, status,
                 resolution_action, resolution_comment, created_at, resolved_at, recommended_action)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                format!("DEC-BENCH-{:03}", index + 1),
                work_package_id,
                "BLUEPRINT_BOUNDARY",
                background,
                options_json,
                advice,
                status,
                resolution_action,
                resolution_comment,
                1_800_000_000_000_i64 + index as i64,
                resolved_at,
                "ACCEPT_ADVICE",
            ],
        )
        .expect("insert benchmark decision");
        if is_open {
            tx.execute(
                "UPDATE work_packages SET status = 'BLOCKED_ON_HUMAN', blocked_from = 'IN_REVIEW' WHERE id = ?1",
                params![work_package_id],
            )
            .expect("mark blocked package");
        } else {
            tx.execute(
                "UPDATE work_packages SET status = 'DONE' WHERE id = ?1",
                params![work_package_id],
            )
            .expect("mark done package");
        }
    }

    let existing_events: i64 = tx
        .query_row("SELECT COUNT(*) FROM timeline_events", [], |row| row.get(0))
        .expect("count seeded events");
    let missing_events = (TIMELINE_TARGET - existing_events).max(0) as usize;
    let large_payload = json!({
        "summary": "实现完成，已通过本地校验并提交，请审阅真实 diff 与校验证据。",
        "passed": true,
        "diff_stat": " src/bench.rs | 240 ++++++++++++++++++++----\n tests/bench.rs | 80 +++++++---\n 2 files changed, 280 insertions(+), 40 deletions(-)\n",
        "diff_preview": "diff --git a/src/bench.rs b/src/bench.rs\n".to_owned()
            + &"+ // 模拟真实交工单的 diff 预览内容，用于测量时间轴载荷与 SSE 回放体积。\n".repeat(14),
        "verify_cmd": "cargo test --test bench",
        "verify_exit_code": 0,
        "verify_output": "test result: ok. 42 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.21s\n",
        "changed_files": ["src/bench.rs", "tests/bench.rs"],
        "remaining_risks": "无已知风险",
    })
    .to_string();
    let small_payload = json!({
        "detail": "基准事件：模拟心跳、会话与门禁状态变更的精简载荷。",
        "index": 1,
    })
    .to_string();
    let small_types = [
        "handoff_saved",
        "session_registered",
        "gate_passed",
        "work_package_state_changed",
        "session_rotated",
    ];
    {
        let mut statement = tx
            .prepare(
                "INSERT INTO timeline_events
                    (initiative_id, work_package_id, event_type, actor, session_id, payload, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .expect("prepare event insert");
        for index in 0..missing_events {
            let (work_package_id, initiative_id) = package_ids[index % package_ids.len()];
            let (event_type, actor, payload, session_id) = if index % 8 < 5 {
                (
                    "submission_received",
                    "lead",
                    large_payload.as_str(),
                    Some("bench-session"),
                )
            } else {
                (
                    small_types[index % small_types.len()],
                    "system",
                    small_payload.as_str(),
                    None,
                )
            };
            statement
                .execute(params![
                    initiative_id,
                    work_package_id,
                    event_type,
                    actor,
                    session_id,
                    payload,
                    1_800_000_000_000_i64 + index as i64,
                ])
                .expect("insert benchmark event");
        }
    }
    tx.commit().expect("commit benchmark seed");

    for (table, expected) in [
        ("initiatives", INITIATIVE_COUNT as i64),
        ("work_packages", TOTAL_PACKAGES as i64),
        ("timeline_events", TIMELINE_TARGET),
        ("decisions", DECISION_COUNT as i64),
    ] {
        let actual: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count benchmark rows");
        assert_eq!(actual, expected, "benchmark fixture table {table}");
    }
    repo_root
}

struct Throughput {
    requests: u64,
    elapsed: Duration,
    rps: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    bytes: u64,
}

async fn measure_get(
    client: &Client,
    url: &str,
    concurrency: usize,
    duration: Duration,
) -> Throughput {
    // Warm the connection pool and SQLite page cache before timing.
    for _ in 0..50 {
        let response = client
            .get(url)
            .header("Accept-Encoding", "identity")
            .send()
            .await
            .expect("warmup request");
        assert_eq!(response.status(), StatusCode::OK, "warmup status for {url}");
        let _ = response.bytes().await.expect("warmup body");
    }

    let started = Instant::now();
    let deadline = started + duration;
    let mut tasks = Vec::with_capacity(concurrency);
    for _ in 0..concurrency {
        let client = client.clone();
        let url = url.to_owned();
        tasks.push(tokio::spawn(async move {
            let mut latencies_us: Vec<u64> = Vec::new();
            let mut bytes: u64 = 0;
            while Instant::now() < deadline {
                let request_started = Instant::now();
                let response = client
                    .get(&url)
                    .header("Accept-Encoding", "identity")
                    .send()
                    .await
                    .expect("benchmark request");
                assert_eq!(response.status(), StatusCode::OK, "status for {url}");
                let body = response.bytes().await.expect("benchmark body");
                latencies_us.push(request_started.elapsed().as_micros() as u64);
                bytes += body.len() as u64;
            }
            (latencies_us, bytes)
        }));
    }
    let mut latencies_us = Vec::new();
    let mut bytes = 0_u64;
    for task in tasks {
        let (task_latencies, task_bytes) = task.await.expect("benchmark worker");
        latencies_us.extend(task_latencies);
        bytes += task_bytes;
    }
    let elapsed = started.elapsed();
    latencies_us.sort_unstable();
    let requests = latencies_us.len() as u64;
    let percentile = |p: f64| -> f64 {
        if latencies_us.is_empty() {
            return 0.0;
        }
        let index = (((latencies_us.len() - 1) as f64) * p).round() as usize;
        latencies_us[index] as f64 / 1_000.0
    };
    Throughput {
        requests,
        elapsed,
        rps: requests as f64 / elapsed.as_secs_f64(),
        p50_ms: percentile(0.50),
        p95_ms: percentile(0.95),
        p99_ms: percentile(0.99),
        bytes,
    }
}

fn count_data_lines(buffer: &[u8]) -> usize {
    buffer
        .split(|byte| *byte == b'\n')
        .filter(|line| line.starts_with(b"data:"))
        .count()
}

async fn collect_sse(
    client: &Client,
    url: &str,
    expected_events: usize,
    hard_timeout: Duration,
) -> (usize, usize) {
    let response = client
        .get(url)
        .header("Accept-Encoding", "identity")
        .send()
        .await
        .expect("open SSE benchmark stream");
    assert_eq!(response.status(), StatusCode::OK, "SSE status for {url}");
    let started = Instant::now();
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    while started.elapsed() < hard_timeout {
        match tokio::time::timeout(Duration::from_millis(800), stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                buffer.extend_from_slice(&chunk);
                if count_data_lines(&buffer) >= expected_events {
                    break;
                }
            }
            Ok(Some(Err(error))) => panic!("SSE stream error: {error}"),
            Ok(None) => break,
            Err(_) => break,
        }
    }
    (count_data_lines(&buffer), buffer.len())
}

async fn fetch_bytes(client: &Client, url: &str, accept_encoding: &str) -> Vec<u8> {
    let response = client
        .get(url)
        .header("Accept-Encoding", accept_encoding)
        .send()
        .await
        .expect("fetch benchmark payload");
    assert_eq!(response.status(), StatusCode::OK, "status for {url}");
    response
        .bytes()
        .await
        .expect("benchmark response bytes")
        .to_vec()
}

fn collect_asset_paths(directory: &Path, prefix: &str, output: &mut Vec<String>) {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .expect("read web assets dir")
        .map(|entry| entry.expect("asset entry"))
        .collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let route = format!("{prefix}/{name}");
        if path.is_dir() {
            collect_asset_paths(&path, &route, output);
        } else {
            output.push(route);
        }
    }
}

async fn static_transport_totals(client: &Client, base: &str) -> [usize; 3] {
    let mut routes = vec!["/".to_owned(), "/panel".to_owned()];
    let assets = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join("assets");
    collect_asset_paths(&assets, "/assets", &mut routes);
    let mut totals = [0_usize; 3];
    for route in routes {
        for (index, encoding) in ["identity", "gzip", "br"].into_iter().enumerate() {
            let bytes = fetch_bytes(client, &format!("{base}{route}"), encoding).await;
            totals[index] += bytes.len();
        }
    }
    totals
}

fn explain_query_plans(path: &Path) -> Vec<(&'static str, String, Vec<String>)> {
    let conn = Connection::open(path).expect("open database for EXPLAIN");
    let mut queries: Vec<(&'static str, String)> = vec![
        (
            "GET /api/work-packages — packages batch",
            format!("SELECT {WORK_PACKAGE_COLUMNS} FROM work_packages ORDER BY id"),
        ),
        (
            "GET /api/work-packages — dependencies batch",
            "SELECT edge.work_package_id, dep.code
               FROM work_package_deps edge
               JOIN work_packages dep ON dep.id = edge.depends_on_id
              ORDER BY edge.work_package_id, dep.code"
                .to_owned(),
        ),
        (
            "GET /api/decisions — all",
            format!("SELECT {DECISION_COLUMNS} FROM decisions WHERE id > 0 ORDER BY id"),
        ),
        (
            "GET /api/decisions?status=OPEN",
            format!(
                "SELECT {DECISION_COLUMNS} FROM decisions WHERE status = 'OPEN' ORDER BY id"
            ),
        ),
        (
            "GET /api/decisions?work_package=1",
            format!(
                "SELECT {DECISION_COLUMNS} FROM decisions WHERE work_package_id = 1 ORDER BY id"
            ),
        ),
        (
            "GET /api/decisions?work_package=1&status=OPEN",
            format!(
                "SELECT {DECISION_COLUMNS} FROM decisions WHERE work_package_id = 1 AND status = 'OPEN' ORDER BY id"
            ),
        ),
        (
            "GET /api/initiatives — list",
            "SELECT id, code, title, repo_path, base_branch, integration_branch, blueprint_markdown, blueprint_version, blueprint_locked, status, max_concurrency, created_at, updated_at FROM initiatives ORDER BY id".to_owned(),
        ),
        (
            "GET /api/events — latest 50 replay",
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at FROM timeline_events ORDER BY id DESC LIMIT 50".to_owned(),
        ),
        (
            "GET /api/work-packages/:id/timeline — latest page",
            "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at FROM timeline_events WHERE work_package_id = 1 ORDER BY id DESC LIMIT 20".to_owned(),
        ),
        (
            "GET /api/status — work package counts by status",
            "SELECT status, COUNT(*) FROM work_packages GROUP BY status".to_owned(),
        ),
        (
            "GET /api/status — decision counts by status",
            "SELECT status, COUNT(*) FROM decisions GROUP BY status".to_owned(),
        ),
        (
            "GET /api/status — architect_review_count",
            "SELECT COUNT(*) FROM timeline_events WHERE event_type IN ('review_approved', 'review_rejected') AND actor = 'architect'".to_owned(),
        ),
    ];
    let mut plans = Vec::new();
    for (name, sql) in queries.drain(..) {
        let mut statement = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap_or_else(|error| panic!("prepare EXPLAIN for {name}: {error}"));
        let rows = statement
            .query_map([], |row| row.get::<_, String>(3))
            .expect("run EXPLAIN QUERY PLAN");
        let detail: Vec<String> = rows.map(|row| row.expect("plan detail")).collect();
        assert!(!detail.is_empty(), "empty plan for {name}");
        plans.push((name, detail.join(" | "), detail));
    }
    plans
}

#[test]
fn explain_query_plans_use_indexes_without_decisions_scan_or_temp_group_by() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db_path = directory.path().join("plans.sqlite3");
    let _repo = seed_benchmark_database(&db_path);
    let plans = explain_query_plans(&db_path);
    for (name, joined, _) in &plans {
        let upper = joined.to_ascii_uppercase();
        assert!(
            !upper.contains("TEMP B-TREE FOR GROUP BY"),
            "unexpected temp B-tree for {name}: {joined}"
        );
        if name.starts_with("GET /api/decisions") {
            assert!(
                !upper.contains("SCAN DECISIONS"),
                "unexpected decisions full scan for {name}: {joined}"
            );
            assert!(
                joined.contains("idx_decisions_status")
                    || joined.contains("idx_decisions_work_package")
                    || joined.contains("idx_decisions_one_open_per_work_package")
                    || joined.contains("USING INTEGER PRIMARY KEY"),
                "decisions list must use an index: {name}: {joined}"
            );
        }
        // The `/api/status` aggregate may scan the covering status index; it
        // must never touch the decisions table itself.
        assert!(
            !upper.contains("SCAN DECISIONS") || upper.contains("USING COVERING INDEX"),
            "unexpected non-covering decisions scan for {name}: {joined}"
        );
        println!("PLAN {name} => {joined}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "performance benchmark: run with --release --ignored --nocapture"]
async fn benchmark_http_throughput_payloads_and_query_plans() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db_path = directory.path().join("bench.sqlite3");
    let _repo_root = seed_benchmark_database(&db_path);
    let git: SharedGitEngine = Arc::new(LocalGitEngine::new(directory.path().join("worktrees")));
    let options = ServerOptions {
        event_capacity: 1024,
        hub_config: Some(HubConfig::default()),
        ..ServerOptions::default()
    };
    let router = server::app(&db_path, git, options).expect("build benchmark router");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind benchmark listener");
    let address = listener.local_addr().expect("benchmark listener address");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://127.0.0.1:{}", address.port());
    let client = Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(64)
        .timeout(Duration::from_secs(30))
        .build()
        .expect("build benchmark HTTP client");

    let concurrency: usize = std::env::var("BENCH_CONCURRENCY")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(16);
    let seconds: u64 = std::env::var("BENCH_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4);
    println!(
        "BENCH dataset initiatives={INITIATIVE_COUNT} work_packages={TOTAL_PACKAGES} timeline_events={TIMELINE_TARGET} decisions={DECISION_COUNT}"
    );
    println!(
        "BENCH settings concurrency={concurrency} duration_s={seconds} warmup=50 identity_encoding"
    );

    for path in ["/api/work-packages", "/api/decisions", "/api/status"] {
        let stats = measure_get(
            &client,
            &format!("{base}{path}"),
            concurrency,
            Duration::from_secs(seconds),
        )
        .await;
        println!(
            "BENCH GET {path} requests={} elapsed_s={:.3} rps={:.1} p50_ms={:.2} p95_ms={:.2} p99_ms={:.2} avg_bytes={:.0}",
            stats.requests,
            stats.elapsed.as_secs_f64(),
            stats.rps,
            stats.p50_ms,
            stats.p95_ms,
            stats.p99_ms,
            stats.bytes as f64 / stats.requests.max(1) as f64
        );
        if path == "/api/work-packages" {
            assert!(
                stats.rps >= 232.0 * 8.0,
                "blueprint A6 requires >= 8x the 232 RPS baseline, got {:.1} RPS",
                stats.rps
            );
        }
    }

    let default_initiatives =
        fetch_bytes(&client, &format!("{base}/api/initiatives"), "identity").await;
    let full_initiatives = fetch_bytes(
        &client,
        &format!("{base}/api/initiatives?include=blueprint"),
        "identity",
    )
    .await;
    assert!(!String::from_utf8_lossy(&default_initiatives).contains("blueprint_markdown"));
    assert!(String::from_utf8_lossy(&full_initiatives).contains("blueprint_markdown"));
    println!(
        "PAYLOAD GET /api/initiatives default_bytes={} include_blueprint_bytes={} omitted_bytes={} reduction_pct={:.1}",
        default_initiatives.len(),
        full_initiatives.len(),
        full_initiatives.len() - default_initiatives.len(),
        100.0 * (1.0 - default_initiatives.len() as f64 / full_initiatives.len() as f64)
    );

    let (default_events, default_bytes) = collect_sse(
        &client,
        &format!("{base}/api/events"),
        usize::MAX,
        Duration::from_millis(900),
    )
    .await;
    let (full_events, full_bytes) = collect_sse(
        &client,
        &format!("{base}/api/events?after_id=0"),
        TIMELINE_TARGET as usize,
        Duration::from_secs(20),
    )
    .await;
    assert_eq!(
        default_events, 50,
        "no-cursor SSE replay must be capped to the newest 50 events"
    );
    assert_eq!(
        full_events, TIMELINE_TARGET as usize,
        "an explicit after_id cursor must replay the full backlog"
    );
    println!(
        "SSE GET /api/events no_cursor events={default_events} bytes={default_bytes}; explicit after_id=0 events={full_events} bytes={full_bytes}; default_is_pct={:.1}",
        if full_bytes == 0 {
            0.0
        } else {
            100.0 * default_bytes as f64 / full_bytes as f64
        }
    );

    let static_totals = static_transport_totals(&client, &base).await;
    println!(
        "STATIC totals identity_bytes={} gzip_bytes={} br_bytes={} gzip_ratio={:.2} br_ratio={:.2}",
        static_totals[0],
        static_totals[1],
        static_totals[2],
        static_totals[0] as f64 / static_totals[1] as f64,
        static_totals[0] as f64 / static_totals[2] as f64
    );

    for (name, joined, _) in explain_query_plans(&db_path) {
        println!("PLAN {name} => {joined}");
    }
    server.abort();
}

#[cfg(windows)]
const LONG_VERIFY_CMD: &str = "node -e \"setTimeout(() => process.exit(0), 4000)\"";
#[cfg(not(windows))]
const LONG_VERIFY_CMD: &str = "sleep 4";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "performance benchmark: run with --release --ignored --nocapture"]
async fn benchmark_git_gate_hot_path() {
    // B-01: a slow verify_cmd must not hold the repository lock that an
    // unrelated work package needs for claim.
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = server.http.clone();
    let initiative = create_locked_initiative(&http, &repo.repo.to_string_lossy()).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [
                    {
                        "code": "BENCH-SLOW",
                        "title": "holds verify",
                        "verify_cmd": LONG_VERIFY_CMD,
                    },
                    {
                        "code": "BENCH-FAST",
                        "title": "claims while verify runs",
                    },
                ]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{packages}");
    let slow = packages[0].clone();
    let fast = packages[1].clone();
    let slow_id = slow["id"].as_i64().expect("slow id");
    let fast_id = fast["id"].as_i64().expect("fast id");
    let _claimed_slow = claim_and_commit(&http, &repo, &slow).await;
    let submit_http = http.clone();
    let submit_task = tokio::spawn(async move {
        submit_http
            .post(
                &format!("/api/work-packages/{slow_id}/submit"),
                Some(json!({"summary": "slow verify benchmark"})),
            )
            .await
    });
    sleep(Duration::from_millis(250)).await;
    assert!(
        !submit_task.is_finished(),
        "the 4s verify_cmd should still be running when claim is measured"
    );
    let claim_started = Instant::now();
    let (status, fast_claimed) = http
        .post(&format!("/api/work-packages/{fast_id}/claim"), None)
        .await;
    let claim_ms = claim_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(status, StatusCode::OK, "{fast_claimed}");
    assert_eq!(fast_claimed["status"], "IN_DEV");
    let (submit_status, submit_body) = timeout(Duration::from_secs(20), submit_task)
        .await
        .expect("slow submit should finish after verify")
        .expect("join slow submit");
    assert_eq!(submit_status, StatusCode::OK, "{submit_body}");
    assert_eq!(submit_body["status"], "IN_REVIEW", "{submit_body}");
    println!("GIT claim_during_4s_verify_ms={claim_ms:.2}");
    drop(server);

    // B-02: wall-clock time for the real approve path (merge-tree fast path
    // when available), including HTTP + SQLite + Git subprocesses.
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = server.http.clone();
    let initiative = create_locked_initiative(&http, &repo.repo.to_string_lossy()).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let package = add_work_package(&http, initiative_id, "BENCH-APPROVE").await;
    let package_id = package["id"].as_i64().expect("package id");
    let _claimed = claim_and_commit(&http, &repo, &package).await;
    let _submitted = submit_for_review(&http, package_id).await;
    let review_started = Instant::now();
    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "benchmark approve"})),
        )
        .await;
    let approve_ms = review_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["action"], "approved");
    assert_eq!(approved["status"], "DONE", "{approved}");
    println!("GIT approve_wall_ms={approve_ms:.2}");

    let package = add_work_package(&http, initiative_id, "BENCH-APPROVE-2").await;
    let package_id = package["id"].as_i64().expect("second package id");
    let _claimed = claim_and_commit(&http, &repo, &package).await;
    let _submitted = submit_for_review(&http, package_id).await;
    let warm_started = Instant::now();
    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "benchmark warm approve"})),
        )
        .await;
    let warm_approve_ms = warm_started.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["status"], "DONE", "{approved}");
    println!("GIT approve_warm_wall_ms={warm_approve_ms:.2}");
}
