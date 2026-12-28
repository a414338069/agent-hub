mod common;

use std::collections::BTreeSet;

use agent_hub::*;
use common::*;
use rusqlite::Connection;

const V2_DECISIONS_REBUILD: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;
CREATE TABLE decisions_v2 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    code TEXT NOT NULL UNIQUE,
    work_package_id INTEGER NOT NULL REFERENCES work_packages(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN (
        'REWORK_BREAKER', 'BLUEPRINT_BOUNDARY', 'MERGE_CONFLICT',
        'EXECUTION_ANOMALY', 'HIGH_RISK'
    )),
    background TEXT NOT NULL,
    options TEXT NOT NULL,
    architect_advice TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('OPEN', 'RESOLVED')),
    resolution_action TEXT CHECK (resolution_action IS NULL OR resolution_action IN (
        'ACCEPT_ADVICE', 'DIRECTIVE', 'RESET_RETRIES_AND_CONTINUE',
        'UPDATE_BLUEPRINT', 'APPROVE_HIGH_RISK', 'CANCEL_WORK_PACKAGE'
    )),
    resolution_comment TEXT,
    created_at INTEGER NOT NULL,
    resolved_at INTEGER,
    CHECK (
        (status = 'OPEN' AND resolution_action IS NULL AND resolved_at IS NULL)
        OR
        (status = 'RESOLVED' AND resolution_action IS NOT NULL AND resolved_at IS NOT NULL)
    )
);
INSERT INTO decisions_v2
    (id, code, work_package_id, kind, background, options, architect_advice, status,
     resolution_action, resolution_comment, created_at, resolved_at)
SELECT id, code, work_package_id, kind, background, options, architect_advice, status,
       resolution_action, resolution_comment, created_at, resolved_at
FROM decisions;
DROP TABLE decisions;
ALTER TABLE decisions_v2 RENAME TO decisions;
CREATE INDEX idx_decisions_work_package ON decisions(work_package_id, id);
CREATE UNIQUE INDEX idx_decisions_one_open_per_work_package
    ON decisions(work_package_id)
    WHERE status = 'OPEN';
DELETE FROM schema_migrations WHERE version >= 3;
COMMIT;
PRAGMA foreign_keys = ON;
"#;

fn column_names(conn: &Connection, table: &str) -> BTreeSet<String> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .expect("prepare table_info");
    statement
        .query_map([], |row| row.get::<_, String>(1))
        .expect("query table_info")
        .map(|name| name.expect("column name"))
        .collect()
}

#[test]
fn v2_database_upgrades_with_null_backfill_and_reapplying_v3_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v2.sqlite3");

    let (initiative_id, old_decision_id, old_background, old_options, old_advice) = {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("create current database");
        assert_eq!(hub.storage_info().unwrap().schema_version, 4);
        let initiative = hub
            .create_initiative(initiative_request())
            .expect("create initiative");
        hub.lock_blueprint(initiative.id).unwrap();
        let package = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("MIG-OLD", "迁移前已有工作包")],
            )
            .unwrap()
            .remove(0);
        hub.claim_work_package(package.id).unwrap();
        let decision = hub
            .report_execution_anomaly(package.id, AnomalyKind::Error, "迁移前错误")
            .unwrap();
        assert_eq!(
            decision.recommended_action,
            Some(ResolutionActionKind::ResetRetriesAndContinue)
        );
        (
            initiative.id,
            decision.id,
            decision.background,
            decision.options,
            decision.architect_advice,
        )
    };

    // Rewrite the decisions table to the exact v2 shape (no recommended_action
    // column) and remove the v3 migration marker, like a real pre-upgrade DB.
    {
        let conn = Connection::open(&path).expect("raw v2 connection");
        conn.execute_batch(V2_DECISIONS_REBUILD)
            .expect("downgrade fixture to v2");
        assert!(!column_names(&conn, "decisions").contains("recommended_action"));
        let max_version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(max_version, 2);
    }

    let new_decision_id;
    {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("upgrade v2 to v3");
        assert_eq!(hub.storage_info().unwrap().schema_version, 4);
        let old = hub
            .get_decision(old_decision_id)
            .expect("old decision still readable");
        assert_eq!(
            old.recommended_action, None,
            "historical rows migrate with NULL, never a guessed recommendation"
        );
        assert_eq!(old.background, old_background);
        assert_eq!(old.options, old_options);
        assert_eq!(old.architect_advice, old_advice);
        assert_eq!(old.kind, DecisionKind::ExecutionAnomaly);

        // New decisions after the same upgrade persist the recommendation.
        let package = hub
            .create_work_packages(
                initiative_id,
                vec![NewWorkPackage::coded("MIG-NEW", "迁移后的新工作包")],
            )
            .unwrap()
            .remove(0);
        assert_eq!(package.status, WorkPackageStatus::ReadyForDev);
        hub.claim_work_package(package.id).unwrap();
        let decision = hub
            .report_execution_anomaly(package.id, AnomalyKind::Error, "迁移后的新错误")
            .unwrap();
        assert_eq!(
            decision.recommended_action,
            Some(ResolutionActionKind::ResetRetriesAndContinue)
        );
        new_decision_id = decision.id;
    }

    {
        let conn = Connection::open(&path).expect("raw v3 connection");
        let names = column_names(&conn, "decisions");
        assert!(names.contains("recommended_action"));
        let (column_type, not_null, default_value): (String, i64, Option<String>) = conn
            .query_row(
                "SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('decisions')
                 WHERE name = 'recommended_action'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .expect("recommended_action column metadata");
        assert_eq!(column_type, "TEXT");
        assert_eq!(not_null, 0, "column must stay nullable");
        assert_eq!(default_value, None);
        let old_raw: Option<String> = conn
            .query_row(
                "SELECT recommended_action FROM decisions WHERE id = ?1",
                rusqlite::params![old_decision_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(old_raw, None);
        let new_raw: Option<String> = conn
            .query_row(
                "SELECT recommended_action FROM decisions WHERE id = ?1",
                rusqlite::params![new_decision_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(new_raw.as_deref(), Some("RESET_RETRIES_AND_CONTINUE"));
        let invalid = conn.execute(
            "UPDATE decisions SET recommended_action = 'BOGUS_ACTION' WHERE id = ?1",
            rusqlite::params![new_decision_id],
        );
        assert!(invalid.is_err(), "CHECK must reject unknown action tokens");

        // Simulate a crash after ALTER/new objects committed but before the
        // migration rows were durable: v3 and the additive v4 are both replayed.
        conn.execute("DELETE FROM schema_migrations WHERE version >= 3", [])
            .expect("remove v3+ markers only");
        let max_version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(max_version, 2);
    }

    let reopened =
        Hub::open(&path, HubConfig::default()).expect("retry v3 without duplicate ALTER");
    assert_eq!(reopened.storage_info().unwrap().schema_version, 4);
    assert_eq!(
        reopened
            .get_decision(old_decision_id)
            .unwrap()
            .recommended_action,
        None
    );
    assert_eq!(
        reopened
            .get_decision(new_decision_id)
            .unwrap()
            .recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let event = reopened
        .timeline_for_work_package(
            reopened
                .get_decision(old_decision_id)
                .unwrap()
                .work_package_id,
        )
        .unwrap()
        .into_iter()
        .find(|event| {
            event.event_type == TimelineEventType::DecisionCreated
                && event.payload["decision_id"] == old_decision_id
        });
    assert!(event.is_some(), "migration keeps decision timeline intact");

    let conn = Connection::open(&path).unwrap();
    let applied: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 3",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 1);
    drop(conn);
    drop(reopened);

    // A normal subsequent reopen is a no-op and remains healthy.
    let stable = Hub::open(&path, HubConfig::default()).expect("stable reopen");
    assert_eq!(stable.storage_info().unwrap().schema_version, 4);
    assert_eq!(
        stable
            .get_decision(old_decision_id)
            .unwrap()
            .recommended_action,
        None
    );
    assert_eq!(
        stable
            .get_decision(new_decision_id)
            .unwrap()
            .recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
}
