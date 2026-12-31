mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_hub::server::{self, AppState, ServerOptions, SharedGitEngine};
use agent_hub::{Hub, HubConfig, LocalGitEngine, NewInitiative, NewWorkPackage, WorkPackageStatus};
use rusqlite::{Connection, params};
use support::{SseReader, TestHttp, open_sse};
use tempfile::TempDir;
use tokio::net::TcpListener;

struct StaleFixture {
    _dir: TempDir,
    db: PathBuf,
    initiative_id: i64,
    package_id: i64,
    heartbeat: i64,
    git: SharedGitEngine,
}

impl StaleFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let db = root.join("hub.sqlite3");
        let worktrees = root.join("worktrees");
        std::fs::create_dir_all(&worktrees).expect("worktree root");
        let (initiative_id, package_id, heartbeat) = {
            let mut hub = Hub::open(&db, HubConfig::default()).expect("open hub");
            let initiative = hub
                .create_initiative(NewInitiative::new(
                    "看门狗巡检",
                    root.to_string_lossy(),
                    "main",
                    "# 看门狗巡检蓝图\n",
                ))
                .expect("create initiative");
            hub.lock_blueprint(initiative.id).expect("lock blueprint");
            let package = hub
                .create_work_packages(
                    initiative.id,
                    vec![NewWorkPackage::coded("WD-001", "失联工作包")],
                )
                .expect("create package")
                .remove(0);
            let claimed = hub.claim_work_package(package.id).expect("claim");
            assert_eq!(claimed.status, WorkPackageStatus::InDev);
            (
                initiative.id,
                package.id,
                claimed.last_heartbeat_at.expect("claim heartbeat"),
            )
        };
        let git: SharedGitEngine = Arc::new(LocalGitEngine::new(worktrees));
        Self {
            _dir: dir,
            db,
            initiative_id,
            package_id,
            heartbeat,
            git,
        }
    }

    fn options(&self) -> ServerOptions {
        ServerOptions {
            event_capacity: 128,
            keep_alive_interval: Duration::from_millis(60),
            hub_url: "http://127.0.0.1:7788".to_owned(),
            desktop_write_token: None,
            harness_env: None,
            hub_config: None,
            antigravity_brain_dir: None,
        }
    }

    fn state(&self) -> AppState {
        let mut options = self.options();
        options.hub_url = "http://127.0.0.1:1".to_owned();
        AppState::open(&self.db, self.git.clone(), options).expect("open app state")
    }

    fn age_heartbeat(&self, age_ms: i64) {
        let stale = self.heartbeat - age_ms;
        let conn = Connection::open(&self.db).expect("raw db connection");
        conn.busy_timeout(Duration::from_secs(2))
            .expect("busy timeout");
        conn.execute(
            "UPDATE work_packages SET last_heartbeat_at = ?1 WHERE id = ?2",
            params![stale, self.package_id],
        )
        .expect("age heartbeat");
    }

    fn status(&self) -> (String, Option<String>) {
        let conn = Connection::open(&self.db).expect("raw db connection");
        conn.query_row(
            "SELECT status, blocked_from FROM work_packages WHERE id = ?1",
            params![self.package_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read package status")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_state_background_watchdog_escalates_an_overdue_in_dev_package() {
    let fixture = StaleFixture::new();
    let timeout_ms = 25 * 60_000_i64;
    fixture.age_heartbeat(timeout_ms + 60_000);

    // The CLI serve path constructs AppState inside spawn_blocking. The
    // periodic task must still attach to the ambient Tokio runtime there.
    let db = fixture.db.clone();
    let git = fixture.git.clone();
    let options = fixture.options();
    let _state = tokio::task::spawn_blocking(move || AppState::open(db, git, options))
        .await
        .expect("join initialization")
        .expect("open state on blocking pool");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut escalated = false;
    while Instant::now() < deadline {
        if fixture.status() == ("BLOCKED_ON_HUMAN".to_owned(), Some("IN_DEV".to_owned())) {
            escalated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        escalated,
        "background watchdog did not run its initial sweep"
    );

    let conn = Connection::open(&fixture.db).expect("raw db connection");
    let (kind, status, background): (String, String, String) = conn
        .query_row(
            "SELECT kind, status, background FROM decisions WHERE work_package_id = ?1",
            params![fixture.package_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("escalation decision");
    assert_eq!(kind, "EXECUTION_ANOMALY");
    assert_eq!(status, "OPEN");
    assert!(background.contains("执行异常"), "{background}");
    assert!(background.contains("timeout"), "{background}");
    assert!(background.contains("25"), "{background}");
    let decisions: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM decisions WHERE work_package_id = ?1",
            params![fixture.package_id],
            |row| row.get(0),
        )
        .expect("count decisions");
    assert_eq!(decisions, 1, "one stall must open exactly one decision");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_sweep_persists_anomaly_and_broadcasts_timeline_events() {
    let fixture = StaleFixture::new();
    let state = fixture.state();
    // Let the automatic startup tick finish while the heartbeat is still fresh.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        fixture.status(),
        ("IN_DEV".to_owned(), None),
        "fresh heartbeat must not be escalated"
    );

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let address = listener.local_addr().expect("local address");
    let app = server::router(state.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let http = TestHttp::new(format!("http://127.0.0.1:{}", address.port()));
    let (status, snapshot) = http.get("/api/status").await;
    assert_eq!(status, reqwest::StatusCode::OK, "{snapshot}");
    let cursor = snapshot["latest_event_id"].as_i64().expect("event cursor");
    let mut stream: SseReader =
        open_sse(&http, &format!("/api/events?after_id={cursor}"), None).await;

    fixture.age_heartbeat(25 * 60_000 + 1);
    let decisions = state
        .run_stall_watchdog_once()
        .await
        .expect("watchdog sweep");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].kind, agent_hub::DecisionKind::ExecutionAnomaly);
    assert_eq!(
        decisions[0].recommended_action,
        Some(agent_hub::ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert!(decisions[0].background.contains("执行异常"));
    assert!(decisions[0].architect_advice.contains("执行证据"));
    assert!(
        decisions[0]
            .options
            .iter()
            .any(|option| option.contains("取消工作包"))
    );

    let state_event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(state_event["event_type"], "work_package_state_changed");
    assert_eq!(state_event["work_package_id"], fixture.package_id);
    assert_eq!(state_event["actor"], "system");
    assert_eq!(state_event["payload"]["from"], "IN_DEV");
    assert_eq!(state_event["payload"]["to"], "BLOCKED_ON_HUMAN");
    assert_eq!(state_event["payload"]["reason"], "execution_anomaly");
    assert_eq!(state_event["payload"]["anomaly"], "timeout");
    assert_eq!(state_event["payload"]["stall_timeout_minutes"], 25);

    let decision_event = stream.next_event(Duration::from_secs(2)).await;
    assert_eq!(decision_event["event_type"], "decision_created");
    assert_eq!(decision_event["work_package_id"], fixture.package_id);
    assert_eq!(decision_event["payload"]["kind"], "EXECUTION_ANOMALY");
    assert_eq!(decision_event["payload"]["status"], "OPEN");
    assert_eq!(
        decision_event["payload"]["recommended_action"],
        "RESET_RETRIES_AND_CONTINUE"
    );
    assert_eq!(decision_event["payload"]["decision_id"], decisions[0].id);

    let (code, package) = http
        .get(&format!("/api/work-packages/{}", fixture.package_id))
        .await;
    assert_eq!(code, reqwest::StatusCode::OK, "{package}");
    assert_eq!(package["status"], "BLOCKED_ON_HUMAN");
    assert_eq!(package["blocked_from"], "IN_DEV");
    let (_, open) = http.get("/api/decisions?status=OPEN").await;
    let entries = open.as_array().expect("open decisions");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["kind"], "EXECUTION_ANOMALY");
    assert_eq!(entries[0]["id"], decisions[0].id);
    assert_eq!(
        entries[0]["recommended_action"],
        "RESET_RETRIES_AND_CONTINUE"
    );
    assert_eq!(
        entries[0]["architect_advice"].as_str().expect("advice"),
        decisions[0].architect_advice
    );
    assert_eq!(
        entries[0]["background"].as_str().expect("background"),
        decisions[0].background
    );

    // The same overdue package is not escalated twice on the next sweep.
    assert!(
        state
            .run_stall_watchdog_once()
            .await
            .expect("second sweep")
            .is_empty()
    );
    let conn = Connection::open(&fixture.db).expect("raw db connection");
    let timeline_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM timeline_events
             WHERE work_package_id = ?1
               AND (event_type = 'decision_created'
                    OR (event_type = 'work_package_state_changed' AND payload LIKE '%execution_anomaly%'))",
            params![fixture.package_id],
            |row| row.get(0),
        )
        .expect("count escalation timeline events");
    assert_eq!(timeline_count, 2);
    let initiative_status: String = conn
        .query_row(
            "SELECT status FROM initiatives WHERE id = ?1",
            params![fixture.initiative_id],
            |row| row.get(0),
        )
        .expect("initiative status");
    assert_eq!(
        initiative_status, "ACTIVE",
        "per-package timeout does not pause initiative"
    );
    server_task.abort();
}
