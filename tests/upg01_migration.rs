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
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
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
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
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
        assert_eq!(
            old.owner_tier,
            OwnerTier::Human,
            "historical decisions default to the human tier"
        );
        assert_eq!(old.trigger_source, None);
        assert_eq!(old.resolved_by, None);
        assert_eq!(old.escalated_from_tier, None);
        assert_eq!(old.escalated_at, None);
        assert_eq!(old.human_brief, None);
        assert_eq!(old.raw_evidence, None);
        assert_eq!(
            hub.get_work_package(old.work_package_id)
                .unwrap()
                .architect_interventions,
            0
        );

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
    assert_eq!(reopened.storage_info().unwrap().schema_version, 7);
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
    assert_eq!(stable.storage_info().unwrap().schema_version, 7);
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

#[test]
fn v5_migration_is_replay_safe_and_adds_two_tier_usage_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v5.sqlite3");
    {
        let hub = Hub::open(&path, HubConfig::default()).expect("open v5 database");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
    }
    let conn = Connection::open(&path).unwrap();
    for column in [
        "owner_tier",
        "trigger_source",
        "resolved_by",
        "escalated_from_tier",
        "escalated_at",
        "human_brief",
        "raw_evidence",
    ] {
        assert!(
            column_names(&conn, "decisions").contains(column),
            "missing decisions.{column}"
        );
    }
    assert!(
        column_names(&conn, "work_packages").contains("architect_interventions"),
        "missing work_packages.architect_interventions"
    );
    let control = column_names(&conn, "hub_control");
    assert!(control.contains("handoff_token_threshold"));
    assert!(control.contains("handoff_round_threshold"));
    let ledger = column_names(&conn, "token_usage_ledger");
    for column in [
        "id",
        "initiative_id",
        "work_package_id",
        "seat",
        "session_id",
        "harness",
        "model",
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "context_peak_tokens",
        "turns_count",
        "source",
        "updated_at",
    ] {
        assert!(
            ledger.contains(column),
            "missing token_usage_ledger.{column}"
        );
    }
    let owner_tier_column: (String, i64, Option<String>) = conn
        .query_row(
            "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('decisions')
             WHERE name = 'owner_tier'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("owner_tier metadata");
    assert_eq!(owner_tier_column.0, "TEXT");
    assert_eq!(owner_tier_column.1, 1, "owner_tier must be NOT NULL");
    assert!(
        owner_tier_column
            .2
            .as_deref()
            .is_some_and(|value| value.contains("HUMAN")),
        "{owner_tier_column:?}"
    );
    let interventions: (i64, Option<String>) = conn
        .query_row(
            "SELECT \"notnull\", dflt_value FROM pragma_table_info('work_packages')
             WHERE name = 'architect_interventions'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("interventions metadata");
    assert_eq!(interventions.0, 1);
    assert_eq!(interventions.1.as_deref(), Some("0"));

    // Simulate a crash after every v5 DDL committed but before the marker:
    // replay must skip existing columns instead of failing with duplicate ALTER.
    conn.execute("DELETE FROM schema_migrations WHERE version = 5", [])
        .expect("remove v5 marker only");
    drop(conn);
    {
        let reopened = Hub::open(&path, HubConfig::default()).expect("replay v5");
        assert_eq!(reopened.storage_info().unwrap().schema_version, 7);
    }

    // Half-applied v5: columns exist, but the ledger table/index and the v5+v6
    // markers are absent (v6 depends on the ledger created by v5).
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "DROP TABLE token_usage_ledger;
         DROP INDEX idx_decisions_owner_tier_status;
         DELETE FROM schema_migrations WHERE version >= 5;",
    )
    .expect("simulate half-applied v5");
    drop(conn);
    let hub = Hub::open(&path, HubConfig::default()).expect("replay half-applied v5");
    assert_eq!(hub.storage_info().unwrap().schema_version, 7);
    drop(hub);

    let conn = Connection::open(&path).unwrap();
    let ledger_harness: (String, i64) = conn
        .query_row(
            "SELECT type, \"notnull\" FROM pragma_table_info('token_usage_ledger')
             WHERE name = 'harness'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("ledger harness metadata");
    assert_eq!(ledger_harness.0, "TEXT");
    assert_eq!(
        ledger_harness.1, 0,
        "v6 must rebuild the recreated v5 ledger with a nullable harness"
    );
    let insert_null = conn.execute(
        "INSERT INTO token_usage_ledger
            (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
         VALUES (1, NULL, 'architect', 's', 'h', 'm', 0)",
        [],
    );
    assert!(insert_null.is_ok(), "ledger table must have been recreated");
    assert!(
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
             VALUES (1, NULL, 'architect', 's', 'h', 'm', 0)",
            [],
        )
        .is_err(),
        "the COALESCE(work_package_id, 0) unique index must reject a duplicate NULL key"
    );
    assert!(
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
             VALUES (1, 1, 'architect', 's', 'h', 'm', 0)",
            [],
        )
        .is_ok(),
        "a non-NULL work package is a distinct key"
    );
    assert!(
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
             VALUES (1, NULL, 'boss', 's', 'h', 'm', 0)",
            [],
        )
        .is_err(),
        "seat CHECK must reject unknown seats"
    );
    // The unique expression index must be usable as an UPSERT conflict target.
    assert!(
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
             VALUES (1, NULL, 'architect', 's', 'h', 'm', 1)
             ON CONFLICT(initiative_id, COALESCE(work_package_id, 0), seat, session_id, model)
             DO UPDATE SET updated_at = excluded.updated_at",
            [],
        )
        .is_ok(),
        "SQLite must accept the expression conflict target"
    );
    let updated_at: i64 = conn
        .query_row(
            "SELECT updated_at FROM token_usage_ledger
              WHERE initiative_id = 1 AND work_package_id IS NULL AND model = 'm'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(updated_at, 1);
    assert!(
        conn.execute(
            "UPDATE decisions SET owner_tier = 'GOD' WHERE id = -1",
            [],
        )
        .is_ok(),
        "no rows means the CHECK does not run"
    );
}

#[test]
fn v4_database_upgrades_to_v5_preserving_rows_and_backfilling_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v4.sqlite3");

    let (initiative_id, package_id, decision_id, old_background, old_options, old_advice) = {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("create current database");
        let initiative = hub
            .create_initiative(initiative_request())
            .expect("create initiative");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let package = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("MIG-V4", "v4 已有工作包")],
            )
            .expect("create package")
            .remove(0);
        hub.claim_work_package(package.id).expect("claim package");
        let decision = hub
            .report_execution_anomaly(package.id, AnomalyKind::Error, "v4 迁移前错误")
            .expect("create decision");
        (
            initiative.id,
            package.id,
            decision.id,
            decision.background,
            decision.options,
            decision.architect_advice,
        )
    };

    // Rewrite the live schema into the exact pre-v5 shape (no new columns,
    // no ledger table, only migrations 1..=4 recorded). Existing rows stay.
    {
        let conn = Connection::open(&path).expect("raw v4 connection");
        conn.execute_batch(
            r#"
            DROP INDEX IF EXISTS idx_decisions_owner_tier_status;
            ALTER TABLE decisions DROP COLUMN owner_tier;
            ALTER TABLE decisions DROP COLUMN trigger_source;
            ALTER TABLE decisions DROP COLUMN resolved_by;
            ALTER TABLE decisions DROP COLUMN escalated_from_tier;
            ALTER TABLE decisions DROP COLUMN escalated_at;
            ALTER TABLE decisions DROP COLUMN human_brief;
            ALTER TABLE decisions DROP COLUMN raw_evidence;
            ALTER TABLE work_packages DROP COLUMN architect_interventions;
            ALTER TABLE work_packages DROP COLUMN claimed_harness;
            ALTER TABLE hub_control DROP COLUMN handoff_token_threshold;
            ALTER TABLE hub_control DROP COLUMN handoff_round_threshold;
            ALTER TABLE initiatives DROP COLUMN delivery_harnesses;
            ALTER TABLE initiatives DROP COLUMN architect_harness;
            ALTER TABLE initiatives DROP COLUMN profile_name;
            ALTER TABLE initiatives DROP COLUMN profile_id;
            DROP TABLE IF EXISTS token_usage_ledger;
            DELETE FROM schema_migrations WHERE version >= 5;
            "#,
        )
        .expect("downgrade fixture to v4");
        let max_version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(max_version, 4, "fixture must look like a real v4 database");
        let decisions = column_names(&conn, "decisions");
        assert!(!decisions.contains("owner_tier"));
        assert!(!decisions.contains("human_brief"));
        assert!(!column_names(&conn, "work_packages").contains("architect_interventions"));
        assert!(!column_names(&conn, "hub_control").contains("handoff_token_threshold"));
        let ledger_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'token_usage_ledger'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ledger_exists, 0);
    }

    {
        let hub = Hub::open(&path, HubConfig::default()).expect("upgrade v4 to v5");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);

        let old = hub
            .get_decision(decision_id)
            .expect("v4 decision survives migration");
        assert_eq!(old.background, old_background);
        assert_eq!(old.options, old_options);
        assert_eq!(old.architect_advice, old_advice);
        assert_eq!(old.kind, DecisionKind::ExecutionAnomaly);
        assert_eq!(old.status, DecisionStatus::Open);
        assert_eq!(
            old.owner_tier,
            OwnerTier::Human,
            "legacy v4 decisions default to the owner tier, never guessed ARCHITECT"
        );
        assert_eq!(old.trigger_source, None);
        assert_eq!(old.resolved_by, None);
        assert_eq!(old.escalated_from_tier, None);
        assert_eq!(old.escalated_at, None);
        assert_eq!(old.human_brief, None);
        assert_eq!(old.raw_evidence, None);

        let package = hub
            .get_work_package(package_id)
            .expect("v4 work package survives migration");
        assert_eq!(package.status, WorkPackageStatus::BlockedOnHuman);
        assert_eq!(package.architect_interventions, 0);
        assert_eq!(package.claimed_harness, None);
        assert_eq!(
            package.code, "MIG-V4",
            "existing package identity must be preserved"
        );
        assert_eq!(hub.config().handoff_token_threshold, 400_000);
        assert_eq!(hub.config().handoff_round_threshold, 3);
    }

    // The recreated ledger is live and idempotent (with a nullable v6 harness
    // column), and reopening keeps both the old rows and the new v5 data.
    {
        let conn = Connection::open(&path).expect("raw v5 connection");
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model,
                 input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                 context_peak_tokens, turns_count, source, updated_at)
             VALUES (?1, NULL, 'architect', 'v4-session', 'antigravity', 'gemini',
                     10, 2, 3, 1, 12, 1, 'transcript', 1)",
            [initiative_id],
        )
        .expect("insert usage row after migration");
        conn.execute(
            "INSERT INTO token_usage_ledger
                (initiative_id, work_package_id, seat, session_id, harness, model,
                 input_tokens, updated_at)
             VALUES (?1, NULL, 'architect', 'v4-session-null-harness', NULL, 'gemini', 5, 1)",
            [initiative_id],
        )
        .expect("v6 harness column must accept NULL");
    }
    {
        let hub = Hub::open(&path, HubConfig::default()).expect("reopen upgraded database");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
        assert_eq!(hub.get_decision(decision_id).unwrap().id, decision_id);
        let usage = hub
            .initiative_usage(initiative_id)
            .expect("usage aggregates after reopen");
        assert_eq!(usage.total.entries, 2);
        assert_eq!(
            usage
                .by_seat
                .get("architect")
                .expect("architect seat")
                .input_tokens,
            15
        );
        assert_eq!(
            usage.by_seat.get("lead").expect("lead seat").entries,
            0,
            "both seats are always present even without lead rows"
        );
        assert_eq!(usage.initiative_overhead.entries, 2);
        assert_eq!(usage.by_harness["antigravity"].input_tokens, 10);
        assert_eq!(usage.by_harness["unknown"].input_tokens, 5);
    }
}

const V5_LEDGER_REBUILD: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;
CREATE TABLE token_usage_ledger_v5 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    initiative_id INTEGER NOT NULL,
    work_package_id INTEGER,
    seat TEXT NOT NULL CHECK (seat IN ('architect', 'lead')),
    session_id TEXT NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    cache_read_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0),
    context_peak_tokens INTEGER NOT NULL DEFAULT 0 CHECK (context_peak_tokens >= 0),
    turns_count INTEGER NOT NULL DEFAULT 0 CHECK (turns_count >= 0),
    source TEXT NOT NULL DEFAULT 'exact_events',
    updated_at INTEGER NOT NULL
);
INSERT INTO token_usage_ledger_v5
    (id, initiative_id, work_package_id, seat, session_id, harness, model,
     input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
     context_peak_tokens, turns_count, source, updated_at)
SELECT id, initiative_id, work_package_id, seat, session_id, harness, model,
       input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
       context_peak_tokens, turns_count, source, updated_at
FROM token_usage_ledger;
DROP TABLE token_usage_ledger;
ALTER TABLE token_usage_ledger_v5 RENAME TO token_usage_ledger;
CREATE UNIQUE INDEX idx_token_usage_ledger_unique
    ON token_usage_ledger(
        initiative_id,
        COALESCE(work_package_id, 0),
        seat,
        session_id,
        model
    );
CREATE INDEX idx_token_usage_ledger_initiative
    ON token_usage_ledger(initiative_id, work_package_id);
ALTER TABLE work_packages DROP COLUMN claimed_harness;
ALTER TABLE initiatives DROP COLUMN delivery_harnesses;
ALTER TABLE initiatives DROP COLUMN architect_harness;
ALTER TABLE initiatives DROP COLUMN profile_name;
ALTER TABLE initiatives DROP COLUMN profile_id;
DELETE FROM schema_migrations WHERE version = 6;
DELETE FROM schema_migrations WHERE version = 7;
COMMIT;
PRAGMA foreign_keys = ON;
"#;

#[test]
fn v6_migration_rebuilds_not_null_harness_idempotently_and_preserves_v5_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v6.sqlite3");
    let (initiative_id, package_id, row_id) = {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("create current database");
        let initiative = hub
            .create_initiative(initiative_request())
            .expect("create initiative");
        hub.lock_blueprint(initiative.id).unwrap();
        let package = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("MIG-V6", "v6 迁移工作包")],
            )
            .unwrap()
            .remove(0);
        hub.claim_work_package(package.id).unwrap();
        let entry = hub
            .report_usage(UsageReport {
                initiative_id: initiative.id,
                work_package_id: Some(package.id),
                seat: Seat::Lead,
                session_id: "v5-session".to_owned(),
                harness: Some("dsh_desktop".to_owned()),
                model: "m-v5".to_owned(),
                input_tokens: 120,
                output_tokens: 30,
                cache_read_tokens: 40,
                cache_write_tokens: 5,
                context_peak_tokens: 150,
                turns_count: 3,
                source: "exact_events".to_owned(),
            })
            .expect("report usage on current schema");
        (initiative.id, package.id, entry.id)
    };

    // Rewrite the live schema into the exact v5 shape: ledger harness is NOT
    // NULL, claimed_harness is absent, and the v6 marker is missing.
    {
        let conn = Connection::open(&path).expect("raw v5 connection");
        conn.execute_batch(V5_LEDGER_REBUILD)
            .expect("downgrade fixture to v5");
        assert!(!column_names(&conn, "work_packages").contains("claimed_harness"));
        let harness_notnull: i64 = conn
            .query_row(
                "SELECT \"notnull\" FROM pragma_table_info('token_usage_ledger')
                 WHERE name = 'harness'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            harness_notnull, 1,
            "fixture must look like a real v5 ledger"
        );
        let max_version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(max_version, 5);
        assert!(
            conn.execute(
                "INSERT INTO token_usage_ledger
                    (initiative_id, work_package_id, seat, session_id, harness, model, updated_at)
                 VALUES (?1, NULL, 'lead', 's', NULL, 'm', 0)",
                [initiative_id],
            )
            .is_err(),
            "v5 ledger must reject a NULL harness before the upgrade"
        );
    }

    let (rebuilt_package, rebuilt_entry);
    {
        let hub = Hub::open(&path, HubConfig::default()).expect("upgrade v5 to v6");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
        let package = hub.get_work_package(package_id).expect("package survives");
        assert_eq!(package.claimed_harness, None);
        assert_eq!(package.code, "MIG-V6");
        let conn = Connection::open(&path).unwrap();
        let ledger = column_names(&conn, "token_usage_ledger");
        for column in [
            "id",
            "initiative_id",
            "work_package_id",
            "seat",
            "session_id",
            "harness",
            "model",
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "context_peak_tokens",
            "turns_count",
            "source",
            "updated_at",
        ] {
            assert!(
                ledger.contains(column),
                "missing token_usage_ledger.{column}"
            );
        }
        let harness_meta: (String, i64, Option<String>) = conn
            .query_row(
                "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('token_usage_ledger')
                 WHERE name = 'harness'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("ledger harness metadata");
        assert_eq!(harness_meta.0, "TEXT");
        assert_eq!(harness_meta.1, 0, "v6 harness column must be nullable");
        assert_eq!(harness_meta.2, None);
        let claimed_meta: (String, i64, Option<String>) = conn
            .query_row(
                "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('work_packages')
                 WHERE name = 'claimed_harness'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("claimed_harness metadata");
        assert_eq!(claimed_meta.0, "TEXT");
        assert_eq!(claimed_meta.1, 0, "claimed_harness must be nullable");
        assert_eq!(claimed_meta.2, None);
    }

    {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("reopen rebuilt v6 database");
        let usage = hub
            .initiative_usage(initiative_id)
            .expect("usage aggregates after rebuild");
        assert_eq!(
            usage.total.entries, 1,
            "v5 rows must survive the table rebuild"
        );
        assert_eq!(usage.total.input_tokens, 120);
        assert_eq!(usage.total.output_tokens, 30);
        assert_eq!(usage.total.cache_read_tokens, 40);
        assert_eq!(usage.total.cache_write_tokens, 5);
        assert_eq!(usage.total.turns_count, 3);
        assert_eq!(usage.by_harness["dsh_desktop"].input_tokens, 120);
        rebuilt_package = hub.get_work_package(package_id).unwrap();
        rebuilt_entry = hub
            .initiative_usage(initiative_id)
            .unwrap()
            .by_work_package
            .into_iter()
            .find(|entry| entry.work_package_id == package_id)
            .expect("work package usage survives")
            .total;
        assert_eq!(rebuilt_entry.entries, 1);

        // Upsert semantics by the expression unique index still hold, and a
        // report without harness stores NULL (aggregated under "unknown").
        let without_harness = hub
            .report_usage(UsageReport {
                initiative_id,
                work_package_id: None,
                seat: Seat::Architect,
                session_id: "v6-session".to_owned(),
                harness: None,
                model: "m-v6".to_owned(),
                input_tokens: 7,
                output_tokens: 1,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                context_peak_tokens: 7,
                turns_count: 1,
                source: "exact_events".to_owned(),
            })
            .expect("report without harness");
        assert_eq!(without_harness.harness, None);
        let replaced = hub
            .report_usage(UsageReport {
                initiative_id,
                work_package_id: Some(package_id),
                seat: Seat::Lead,
                session_id: "v5-session".to_owned(),
                harness: Some("pi_agent".to_owned()),
                model: "m-v5".to_owned(),
                input_tokens: 130,
                output_tokens: 30,
                cache_read_tokens: 40,
                cache_write_tokens: 5,
                context_peak_tokens: 160,
                turns_count: 4,
                source: "exact_events".to_owned(),
            })
            .expect("re-report same key with a new harness");
        assert_eq!(
            replaced.id, row_id,
            "the rebuilt unique index must keep the original row id"
        );
        assert_eq!(replaced.harness.as_deref(), Some("pi_agent"));
        let usage = hub.initiative_usage(initiative_id).unwrap();
        assert_eq!(usage.total.entries, 2);
        assert_eq!(usage.by_harness["pi_agent"].input_tokens, 130);
        assert_eq!(usage.by_harness["unknown"].input_tokens, 7);
        assert!(!usage.by_harness.contains_key("dsh_desktop"));
    }

    // Replaying v6 after the DDL committed but before the marker was durable:
    // the table is already nullable and claimed_harness already exists, so the
    // migration must converge without a duplicate ALTER or a second rebuild.
    let conn = Connection::open(&path).expect("raw replay connection");
    conn.execute("DELETE FROM schema_migrations WHERE version = 6", [])
        .expect("remove v6 marker only");
    drop(conn);
    let replayed = Hub::open(&path, HubConfig::default()).expect("replay v6");
    assert_eq!(replayed.storage_info().unwrap().schema_version, 7);
    let conn = Connection::open(&path).unwrap();
    let applied: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 6",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 1);
    let harness_notnull: i64 = conn
        .query_row(
            "SELECT \"notnull\" FROM pragma_table_info('token_usage_ledger')
             WHERE name = 'harness'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(harness_notnull, 0);
    let row_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM token_usage_ledger", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(row_count, 2, "replay must not drop ledger rows");
    assert_eq!(rebuilt_package.claimed_harness, None);
}

#[test]
fn v7_migration_adds_nullable_routing_snapshot_and_replays_idempotently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-hub-v7.sqlite3");

    let legacy_id = {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("open current database");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
        let legacy = hub
            .create_initiative(initiative_request())
            .expect("create legacy initiative");
        assert_eq!(legacy.profile_id, None);
        assert_eq!(legacy.profile_name, None);
        assert_eq!(legacy.architect_harness, None);
        assert_eq!(legacy.delivery_harnesses, None);
        legacy.id
    };

    // Rewrite the live schema into the exact v6 shape: the four routing
    // columns are absent and only migrations 1..=6 are recorded.
    {
        let conn = Connection::open(&path).expect("raw v6 connection");
        for column in [
            "profile_id",
            "profile_name",
            "architect_harness",
            "delivery_harnesses",
        ] {
            assert!(
                column_names(&conn, "initiatives").contains(column),
                "fixture missing {column}"
            );
        }
        conn.execute_batch(
            "ALTER TABLE initiatives DROP COLUMN delivery_harnesses;
             ALTER TABLE initiatives DROP COLUMN architect_harness;
             ALTER TABLE initiatives DROP COLUMN profile_name;
             ALTER TABLE initiatives DROP COLUMN profile_id;
             DELETE FROM schema_migrations WHERE version = 7;",
        )
        .expect("downgrade fixture to v6");
        let max_version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(max_version, 6);
        let names = column_names(&conn, "initiatives");
        for column in [
            "profile_id",
            "profile_name",
            "architect_harness",
            "delivery_harnesses",
        ] {
            assert!(
                !names.contains(column),
                "v6 fixture must not have {column}"
            );
        }
    }

    // Upgrading to v7 adds the four nullable columns and keeps legacy rows
    // unrestricted (NULL in all four columns).
    {
        let mut hub = Hub::open(&path, HubConfig::default()).expect("upgrade v6 to v7");
        assert_eq!(hub.storage_info().unwrap().schema_version, 7);
        let legacy = hub
            .get_initiative(legacy_id)
            .expect("legacy initiative survives");
        assert_eq!(legacy.profile_id, None);
        assert_eq!(legacy.profile_name, None);
        assert_eq!(legacy.architect_harness, None);
        assert_eq!(legacy.delivery_harnesses, None);

        hub.lock_blueprint(legacy_id).expect("lock legacy blueprint");
        let package = hub
            .create_work_packages(
                legacy_id,
                vec![NewWorkPackage::coded("MIG-V7", "v7 迁移前旧需求单工作包")],
            )
            .unwrap()
            .remove(0);
        assert_eq!(package.status, WorkPackageStatus::ReadyForDev);
        hub.claim_work_package(package.id)
            .expect("legacy NULL routing must stay unrestricted");

        let mut profiled = initiative_request();
        profiled.code = Some("REQ-V7-ROUTED".into());
        profiled.title = "v7 编队快照需求单".into();
        profiled.profile_id = Some("pure-dsh".into());
        profiled.profile_name = Some("纯 DSH 闭环".into());
        profiled.architect_harness = Some(HarnessId::DshDesktop);
        profiled.delivery_harnesses = Some(vec![HarnessId::DshDesktop, HarnessId::PiAgent]);
        let created = hub
            .create_initiative(profiled)
            .expect("create routed initiative");
        assert_eq!(created.profile_id.as_deref(), Some("pure-dsh"));
        assert_eq!(created.profile_name.as_deref(), Some("纯 DSH 闭环"));
        assert_eq!(created.architect_harness, Some(HarnessId::DshDesktop));
        assert_eq!(
            created.delivery_harnesses,
            Some(vec![HarnessId::DshDesktop, HarnessId::PiAgent])
        );
    }

    // Raw schema metadata: every new column is nullable TEXT with no default.
    let conn = Connection::open(&path).expect("raw metadata connection");
    for column in [
        "profile_id",
        "profile_name",
        "architect_harness",
        "delivery_harnesses",
    ] {
        let (column_type, not_null, default_value): (String, i64, Option<String>) = conn
            .query_row(
                "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('initiatives')
                 WHERE name = ?1",
                rusqlite::params![column],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap_or_else(|error| panic!("missing initiatives.{column}: {error}"));
        assert_eq!(column_type, "TEXT", "{column}");
        assert_eq!(not_null, 0, "initiatives.{column} must stay nullable");
        assert_eq!(
            default_value, None,
            "initiatives.{column} must have no default"
        );
    }
    let legacy_raw: Option<String> = conn
        .query_row(
            "SELECT delivery_harnesses FROM initiatives WHERE id = ?1",
            rusqlite::params![legacy_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(legacy_raw, None);
    let routed_raw: Option<String> = conn
        .query_row(
            "SELECT delivery_harnesses FROM initiatives WHERE code = 'REQ-V7-ROUTED'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(routed_raw.as_deref(), Some(r#"["dsh_desktop","pi_agent"]"#));
    let marker_name: String = conn
        .query_row(
            "SELECT name FROM schema_migrations WHERE version = 7",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marker_name, "workflow_profiles_and_delivery_routing");
    drop(conn);

    // Replay after a crash between DDL and the marker: the columns already
    // exist, so the migration converges without duplicate ALTERs.
    let conn = Connection::open(&path).expect("raw replay connection");
    conn.execute("DELETE FROM schema_migrations WHERE version = 7", [])
        .expect("remove v7 marker only");
    drop(conn);
    let replayed = Hub::open(&path, HubConfig::default()).expect("replay v7");
    assert_eq!(replayed.storage_info().unwrap().schema_version, 7);
    let routed = replayed
        .list_initiatives()
        .unwrap()
        .into_iter()
        .find(|initiative| initiative.code == "REQ-V7-ROUTED")
        .expect("routed initiative survives replay");
    assert_eq!(routed.profile_id.as_deref(), Some("pure-dsh"));
    assert_eq!(
        routed.delivery_harnesses,
        Some(vec![HarnessId::DshDesktop, HarnessId::PiAgent])
    );
    drop(replayed);
    let conn = Connection::open(&path).unwrap();
    let applied: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 7",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 1);
}

#[test]
fn initiative_routing_updated_event_type_round_trips() {
    assert_eq!(
        TimelineEventType::InitiativeRoutingUpdated.as_str(),
        "initiative_routing_updated"
    );
    assert_eq!(
        TimelineEventType::parse("initiative_routing_updated").unwrap(),
        TimelineEventType::InitiativeRoutingUpdated
    );
    assert_eq!(
        serde_json::to_string(&TimelineEventType::InitiativeRoutingUpdated).unwrap(),
        "\"initiative_routing_updated\""
    );
}
