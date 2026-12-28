mod common;

use std::collections::HashSet;
use std::sync::Arc;

use agent_hub::*;
use common::*;
use rusqlite::Connection;

#[test]
fn file_database_uses_wal_foreign_keys_and_reopening_preserves_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub.sqlite3");
    let (initiative_id, package_id) = {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("open file hub");
        let info = hub.storage_info().expect("storage info");
        assert_eq!(info.journal_mode, "wal");
        assert!(info.foreign_keys);
        assert_eq!(info.schema_version, 4);
        let initiative = hub
            .create_initiative(initiative_request())
            .expect("create initiative");
        let packages = hub
            .create_work_packages(initiative.id, vec![NewWorkPackage::new("持久化工作包")])
            .expect("create package");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let _ = hub
            .claim_work_package(packages[0].id)
            .expect("claim package");
        (initiative.id, packages[0].id)
    };

    let conn = Connection::open(&path).expect("open raw sqlite connection");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    let tables: HashSet<String> = {
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .unwrap();
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap();
        let mut tables = HashSet::new();
        for row in rows {
            tables.insert(row.unwrap());
        }
        tables
    };
    for table in [
        "initiatives",
        "work_packages",
        "work_package_deps",
        "timeline_events",
        "session_chain",
        "handoffs",
        "decisions",
        "schema_migrations",
        "hub_control",
        "code_sequences",
    ] {
        assert!(tables.contains(table), "missing table {table}");
    }
    let foreign_key_count = {
        let mut statement = conn
            .prepare("PRAGMA foreign_key_list(work_package_deps)")
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .count()
    };
    assert_eq!(foreign_key_count, 2);
    let migrations: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(migrations, 4);
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    let invalid_insert = conn.execute(
        "INSERT INTO work_package_deps (work_package_id, depends_on_id) VALUES (?1, ?2)",
        rusqlite::params![package_id, 999_999_i64],
    );
    assert!(
        invalid_insert.is_err(),
        "foreign key must reject a missing dependency"
    );
    drop(conn);

    let hub = Hub::open(&path, HubConfig::default()).expect("reopen file hub");
    let info = hub.storage_info().expect("reopened storage info");
    assert_eq!(info.schema_version, 4);
    assert_eq!(info.journal_mode, "wal");
    assert!(info.foreign_keys);
    let initiative = hub.get_initiative(initiative_id).unwrap();
    assert!(initiative.blueprint_locked);
    let package = hub.get_work_package(package_id).unwrap();
    assert_eq!(package.status, WorkPackageStatus::InDev);
    assert!(!hub.list_timeline_events(initiative_id).unwrap().is_empty());
}

#[test]
fn reopening_a_v1_database_applies_the_v2_control_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v1.sqlite3");
    {
        let hub = Hub::open(&path, HubConfig::default()).expect("create current database");
        assert_eq!(hub.storage_info().unwrap().schema_version, 4);
    }
    {
        // Simulate a database written before v2 existed: only the additive
        // internal control table and its migration row are absent.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP TABLE hub_control;
             DELETE FROM schema_migrations WHERE version = 2;",
        )
        .unwrap();
    }
    let mut hub = Hub::open(&path, HubConfig::default()).expect("open v1 database");
    assert_eq!(hub.storage_info().unwrap().schema_version, 4);
    assert!(
        hub.pause_all()
            .expect("pause on migrated database")
            .is_empty()
    );
    assert!(matches!(
        hub.create_initiative(initiative_request()),
        Err(HubError::GloballyPaused)
    ));
    assert!(
        hub.resume_all()
            .expect("resume on migrated database")
            .is_empty()
    );
    let initiative = hub
        .create_initiative(initiative_request())
        .expect("create initiative after v2 migration");
    assert_eq!(initiative.status, InitiativeStatus::Active);
}

#[test]
fn notifier_receives_committed_events_in_timeline_order() {
    let recorder = Arc::new(RecordingNotifier::default());
    let mut t = TestHub::with_notifier(HubConfig::default(), recorder.clone());
    let initiative = t
        .create_initiative(initiative_request())
        .expect("create initiative");
    let package = t
        .create_work_packages(initiative.id, vec![NewWorkPackage::new("通知接缝")])
        .expect("create package")
        .remove(0);
    let _ = t.lock_blueprint(initiative.id).expect("lock blueprint");
    let wp = t.claim_work_package(package.id).expect("claim");
    let persisted = t.list_timeline_events(initiative.id).unwrap();
    let notified = recorder.recorded();
    assert!(!persisted.is_empty());
    assert_eq!(notified, persisted);
    assert!(persisted.windows(2).all(|pair| pair[0].id < pair[1].id));

    let before = recorder.recorded().len();
    let error = t.complete_merge(wp.id).unwrap_err();
    assert!(matches!(error, HubError::InvalidTransition { .. }));
    assert_eq!(
        recorder.recorded().len(),
        before,
        "failed command must not notify"
    );
    let _ = t.pause_work_package(wp.id).unwrap();
    let after_pause = recorder.recorded();
    assert_eq!(after_pause.len(), before + 1);
    assert_eq!(
        after_pause.last().unwrap().event_type,
        TimelineEventType::WorkPackagePaused
    );
    assert_eq!(after_pause, t.list_timeline_events(initiative.id).unwrap());
}
