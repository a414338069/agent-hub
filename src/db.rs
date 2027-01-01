use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::error::HubError;
use crate::model::now_millis;

const MIGRATION_1: &str = r#"
CREATE TABLE initiatives (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    code TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    repo_path TEXT NOT NULL,
    base_branch TEXT NOT NULL,
    integration_branch TEXT NOT NULL,
    blueprint_markdown TEXT NOT NULL,
    blueprint_version INTEGER NOT NULL DEFAULT 1 CHECK (blueprint_version >= 1),
    blueprint_locked INTEGER NOT NULL DEFAULT 0 CHECK (blueprint_locked IN (0, 1)),
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'PAUSED', 'COMPLETED', 'CANCELLED')),
    max_concurrency INTEGER NOT NULL CHECK (max_concurrency > 0),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE work_packages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    code TEXT NOT NULL UNIQUE,
    initiative_id INTEGER NOT NULL REFERENCES initiatives(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    scope TEXT NOT NULL,
    non_goals TEXT NOT NULL,
    verify_cmd TEXT,
    is_high_risk INTEGER NOT NULL DEFAULT 0 CHECK (is_high_risk IN (0, 1)),
    high_risk_released INTEGER NOT NULL DEFAULT 0 CHECK (high_risk_released IN (0, 1)),
    status TEXT NOT NULL CHECK (status IN (
        'DRAFT', 'BLOCKED_BY_DEP', 'READY_FOR_DEV', 'IN_DEV', 'GATE_CHECKING',
        'IN_REVIEW', 'MERGING', 'DONE', 'BLOCKED_ON_HUMAN', 'PAUSED', 'CANCELLED'
    )),
    paused_from TEXT CHECK (paused_from IS NULL OR paused_from IN (
        'DRAFT', 'BLOCKED_BY_DEP', 'READY_FOR_DEV', 'IN_DEV', 'GATE_CHECKING',
        'IN_REVIEW', 'MERGING', 'BLOCKED_ON_HUMAN'
    )),
    blocked_from TEXT CHECK (blocked_from IS NULL OR blocked_from IN (
        'DRAFT', 'BLOCKED_BY_DEP', 'READY_FOR_DEV', 'IN_DEV', 'GATE_CHECKING',
        'IN_REVIEW', 'MERGING'
    )),
    review_round INTEGER NOT NULL DEFAULT 0 CHECK (review_round >= 0),
    gate_failures INTEGER NOT NULL DEFAULT 0 CHECK (gate_failures >= 0),
    conflict_retries INTEGER NOT NULL DEFAULT 0 CHECK (conflict_retries >= 0),
    worktree_path TEXT,
    branch_name TEXT,
    last_heartbeat_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_work_packages_initiative ON work_packages(initiative_id);
CREATE INDEX idx_work_packages_initiative_status ON work_packages(initiative_id, status);

CREATE TABLE work_package_deps (
    work_package_id INTEGER NOT NULL REFERENCES work_packages(id) ON DELETE CASCADE,
    depends_on_id INTEGER NOT NULL REFERENCES work_packages(id) ON DELETE CASCADE,
    PRIMARY KEY (work_package_id, depends_on_id)
);
CREATE INDEX idx_work_package_deps_upstream ON work_package_deps(depends_on_id);

CREATE TABLE timeline_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    initiative_id INTEGER NOT NULL REFERENCES initiatives(id) ON DELETE CASCADE,
    work_package_id INTEGER REFERENCES work_packages(id) ON DELETE SET NULL,
    event_type TEXT NOT NULL,
    actor TEXT NOT NULL CHECK (actor IN ('owner', 'architect', 'lead', 'system')),
    session_id TEXT,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_timeline_events_initiative ON timeline_events(initiative_id, id);
CREATE INDEX idx_timeline_events_work_package ON timeline_events(work_package_id, id);

CREATE TABLE session_chain (
    work_package_id INTEGER NOT NULL REFERENCES work_packages(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    harness TEXT NOT NULL,
    session_id TEXT NOT NULL,
    seat TEXT NOT NULL CHECK (seat IN ('architect', 'lead')),
    status TEXT NOT NULL CHECK (status IN ('ACTIVE', 'ROTATED', 'FAILED', 'CANCELLED')),
    token_used INTEGER NOT NULL DEFAULT 0 CHECK (token_used >= 0),
    rounds_in_session INTEGER NOT NULL DEFAULT 0 CHECK (rounds_in_session >= 0),
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    PRIMARY KEY (work_package_id, seq),
    UNIQUE (work_package_id, session_id)
);
CREATE UNIQUE INDEX idx_session_chain_one_active_per_seat
    ON session_chain(work_package_id, seat)
    WHERE status = 'ACTIVE';

CREATE TABLE handoffs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_package_id INTEGER NOT NULL REFERENCES work_packages(id) ON DELETE CASCADE,
    source_session_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    progress_summary TEXT NOT NULL,
    changed_files TEXT NOT NULL,
    key_decisions TEXT NOT NULL,
    remaining_risks TEXT NOT NULL,
    next_actions TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (work_package_id, version),
    FOREIGN KEY (work_package_id, source_session_id)
        REFERENCES session_chain(work_package_id, session_id)
);

CREATE TABLE decisions (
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
CREATE INDEX idx_decisions_work_package ON decisions(work_package_id, id);
CREATE UNIQUE INDEX idx_decisions_one_open_per_work_package
    ON decisions(work_package_id)
    WHERE status = 'OPEN';
"#;

// v2 is additive so databases already at v1 are upgraded automatically.
// The flag must survive even with zero initiatives, so it cannot be inferred
// from initiative statuses.
const MIGRATION_2: &str = r#"
CREATE TABLE hub_control (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    globally_paused INTEGER NOT NULL DEFAULT 0 CHECK (globally_paused IN (0, 1)),
    handoff_token_threshold INTEGER CHECK (handoff_token_threshold IS NULL OR handoff_token_threshold > 0),
    handoff_round_threshold INTEGER CHECK (handoff_round_threshold IS NULL OR handoff_round_threshold > 0)
);
INSERT INTO hub_control (id, globally_paused) VALUES (1, 0);
"#;

// v3 is additive and nullable: historical decisions stay readable as NULL
// (no fabricated recommendation), while new decisions persist the architect's
// recommended resolution action.
const MIGRATION_3: &str = r#"
ALTER TABLE decisions ADD COLUMN recommended_action TEXT CHECK (
    recommended_action IS NULL OR recommended_action IN (
        'ACCEPT_ADVICE', 'DIRECTIVE', 'RESET_RETRIES_AND_CONTINUE',
        'UPDATE_BLUEPRINT', 'APPROVE_HIGH_RISK', 'CANCEL_WORK_PACKAGE'
    )
);
"#;

// WP-UPG-01 already consumed schema version 3 for `recommended_action`.
// Keeping the performance DDL in version 4 is what makes existing v3
// databases upgrade: an applied migration row means MIGRATION_3 is never
// replayed. Every statement here is replay-safe after an interrupted deploy.
const MIGRATION_4: &str = r#"
CREATE INDEX IF NOT EXISTS idx_decisions_status ON decisions(status, id);
CREATE INDEX IF NOT EXISTS idx_initiatives_status ON initiatives(status, id);
CREATE INDEX IF NOT EXISTS idx_work_packages_status ON work_packages(status, id);
CREATE TABLE IF NOT EXISTS code_sequences (
    name TEXT PRIMARY KEY,
    next_value INTEGER NOT NULL CHECK (next_value >= 1)
);
CREATE TRIGGER IF NOT EXISTS trg_work_packages_code_sequence
AFTER INSERT ON work_packages
WHEN length(NEW.code) > 3
 AND substr(NEW.code, 1, 3) = 'WP-'
 AND ltrim(substr(NEW.code, 4), '0123456789') = ''
BEGIN
    UPDATE code_sequences
       SET next_value = MAX(next_value, CAST(substr(NEW.code, 4) AS INTEGER) + 1)
     WHERE name = 'work_packages:WP';
END;
CREATE TRIGGER IF NOT EXISTS trg_initiatives_code_sequence
AFTER INSERT ON initiatives
WHEN length(NEW.code) > 4
 AND substr(NEW.code, 1, 4) = 'REQ-'
 AND ltrim(substr(NEW.code, 5), '0123456789') = ''
BEGIN
    UPDATE code_sequences
       SET next_value = MAX(next_value, CAST(substr(NEW.code, 5) AS INTEGER) + 1)
     WHERE name = 'initiatives:REQ';
END;
CREATE TRIGGER IF NOT EXISTS trg_decisions_code_sequence
AFTER INSERT ON decisions
WHEN length(NEW.code) > 4
 AND substr(NEW.code, 1, 4) = 'DEC-'
 AND ltrim(substr(NEW.code, 5), '0123456789') = ''
BEGIN
    UPDATE code_sequences
       SET next_value = MAX(next_value, CAST(substr(NEW.code, 5) AS INTEGER) + 1)
     WHERE name = 'decisions:DEC';
END;
"#;

// v5 adds the two-tier decision columns, the per-package architect
// intervention budget, the persisted runtime config thresholds and the token
// usage ledger. Every ALTER is guarded by `column_exists` because SQLite has
// no `ADD COLUMN IF NOT EXISTS`; replaying a partially applied v5 (for
// example after a crash between DDL and the migration marker) must converge.
const MIGRATION_5_TABLES: &str = r#"
CREATE TABLE IF NOT EXISTS token_usage_ledger (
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
CREATE UNIQUE INDEX IF NOT EXISTS idx_token_usage_ledger_unique
    ON token_usage_ledger(
        initiative_id,
        COALESCE(work_package_id, 0),
        seat,
        session_id,
        model
    );
CREATE INDEX IF NOT EXISTS idx_token_usage_ledger_initiative
    ON token_usage_ledger(initiative_id, work_package_id);
CREATE INDEX IF NOT EXISTS idx_decisions_owner_tier_status
    ON decisions(owner_tier, status, id);
"#;

/// Column additions for v5: `(table, column, column DDL)`.
const MIGRATION_5_COLUMNS: &[(&str, &str, &str)] = &[
    (
        "decisions",
        "owner_tier",
        "owner_tier TEXT NOT NULL DEFAULT 'HUMAN' CHECK (owner_tier IN ('ARCHITECT', 'HUMAN'))",
    ),
    ("decisions", "trigger_source", "trigger_source TEXT"),
    (
        "decisions",
        "resolved_by",
        "resolved_by TEXT CHECK (resolved_by IS NULL OR resolved_by IN ('owner', 'architect', 'system'))",
    ),
    (
        "decisions",
        "escalated_from_tier",
        "escalated_from_tier TEXT CHECK (escalated_from_tier IS NULL OR escalated_from_tier IN ('ARCHITECT'))",
    ),
    ("decisions", "escalated_at", "escalated_at INTEGER"),
    ("decisions", "human_brief", "human_brief TEXT"),
    ("decisions", "raw_evidence", "raw_evidence TEXT"),
    (
        "work_packages",
        "architect_interventions",
        "architect_interventions INTEGER NOT NULL DEFAULT 0 CHECK (architect_interventions >= 0)",
    ),
    (
        "hub_control",
        "handoff_token_threshold",
        "handoff_token_threshold INTEGER CHECK (handoff_token_threshold IS NULL OR handoff_token_threshold > 0)",
    ),
    (
        "hub_control",
        "handoff_round_threshold",
        "handoff_round_threshold INTEGER CHECK (handoff_round_threshold IS NULL OR handoff_round_threshold > 0)",
    ),
];

// v6 adds the nullable `work_packages.claimed_harness` attribution column and
// makes `token_usage_ledger.harness` nullable so reports may omit the harness.
// v5 already created `token_usage_ledger.harness` as `TEXT NOT NULL`; SQLite
// cannot drop a NOT NULL constraint in place, so the ledger is rebuilt inside
// the migration transaction when the column is still NOT NULL. Every step is
// guarded (column existence / nullability) so replaying a partially applied v6
// converges without a duplicate ALTER or a double rebuild.
const MIGRATION_6_LEDGER_DDL: &str = r#"
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    initiative_id INTEGER NOT NULL,
    work_package_id INTEGER,
    seat TEXT NOT NULL CHECK (seat IN ('architect', 'lead')),
    session_id TEXT NOT NULL,
    harness TEXT,
    model TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    cache_read_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cache_write_tokens >= 0),
    context_peak_tokens INTEGER NOT NULL DEFAULT 0 CHECK (context_peak_tokens >= 0),
    turns_count INTEGER NOT NULL DEFAULT 0 CHECK (turns_count >= 0),
    source TEXT NOT NULL DEFAULT 'exact_events',
    updated_at INTEGER NOT NULL
"#;

const MIGRATION_6_LEDGER_INDEXES: &str = r#"
CREATE UNIQUE INDEX IF NOT EXISTS idx_token_usage_ledger_unique
    ON token_usage_ledger(
        initiative_id,
        COALESCE(work_package_id, 0),
        seat,
        session_id,
        model
    );
CREATE INDEX IF NOT EXISTS idx_token_usage_ledger_initiative
    ON token_usage_ledger(initiative_id, work_package_id);
"#;

// v7 is additive so databases already at v6 upgrade automatically: initiatives
// gain a nullable workflow-profile snapshot and delivery-routing allow-list.
// Legacy rows keep NULL in all four columns, which means "unrestricted".
const MIGRATION_7_COLUMNS: &[(&str, &str, &str)] = &[
    ("initiatives", "profile_id", "profile_id TEXT"),
    ("initiatives", "profile_name", "profile_name TEXT"),
    ("initiatives", "architect_harness", "architect_harness TEXT"),
    (
        "initiatives",
        "delivery_harnesses",
        "delivery_harnesses TEXT",
    ),
];

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (1, "initial_schema", MIGRATION_1),
    (2, "global_pause_control", MIGRATION_2),
    (3, "decision_recommended_action", MIGRATION_3),
    (4, "performance_engine", MIGRATION_4),
    (5, "two_tier_decisions_and_usage_ledger", MIGRATION_5_TABLES),
    (6, "claimed_harness_and_nullable_usage_harness", ""),
    (7, "workflow_profiles_and_delivery_routing", ""),
];

fn configure(conn: &Connection, require_wal: bool) -> Result<(), HubError> {
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -65536_i64)?;
    conn.pragma_update(None, "mmap_size", 268_435_456_i64)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "journal_size_limit", 67_108_864_i64)?;
    conn.pragma_update(None, "wal_autocheckpoint", 1000_i64)?;
    if require_wal {
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(HubError::JournalMode(mode));
        }
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), HubError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at INTEGER NOT NULL
        );",
    )?;

    for (version, name, sql) in MIGRATIONS {
        let applied: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
            rusqlite::params![version],
            |row| row.get(0),
        )?;
        if applied {
            continue;
        }
        let tx = conn.transaction()?;
        // MIGRATION_5 uses per-column guards; MIGRATION_3 is also safe when
        // the nullable column already exists (for example after an
        // interrupted/retried deploy or manual backfill): only the missing
        // schema piece is applied, never a second ALTER.
        if *version == 5 {
            apply_migration_5(&tx)?;
        } else if *version == 6 {
            apply_migration_6(&tx)?;
        } else if *version == 7 {
            apply_migration_7(&tx)?;
        } else if *version == 3 && column_exists(&tx, "decisions", "recommended_action")? {
            // Column already present; just record the version below.
        } else {
            tx.execute_batch(sql)?;
        }
        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![version, name, now_millis()],
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn apply_migration_5(conn: &Connection) -> Result<(), HubError> {
    for (table, column, ddl) in MIGRATION_5_COLUMNS {
        if !column_exists(conn, table, column)? {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {ddl};"))?;
        }
    }
    conn.execute_batch(MIGRATION_5_TABLES)?;
    Ok(())
}

fn apply_migration_6(conn: &Connection) -> Result<(), HubError> {
    if !column_exists(conn, "work_packages", "claimed_harness")? {
        conn.execute_batch("ALTER TABLE work_packages ADD COLUMN claimed_harness TEXT;")?;
    }

    match column_not_null(conn, "token_usage_ledger", "harness")? {
        // Nullable already: nothing to rebuild.
        Some(false) => {}
        // Column (or table) missing: create/add the nullable column and ensure
        // the indexes exist.
        None => {
            if table_exists(conn, "token_usage_ledger")? {
                conn.execute_batch("ALTER TABLE token_usage_ledger ADD COLUMN harness TEXT;")?;
            } else {
                conn.execute_batch(&format!(
                    "CREATE TABLE token_usage_ledger ({MIGRATION_6_LEDGER_DDL});"
                ))?;
            }
            conn.execute_batch(MIGRATION_6_LEDGER_INDEXES)?;
        }
        // v5 declared the column NOT NULL: rebuild the table in-place inside
        // the migration transaction so historical rows survive unchanged.
        Some(true) => {
            conn.execute_batch("DROP TABLE IF EXISTS token_usage_ledger_v6;")?;
            conn.execute_batch(&format!(
                "CREATE TABLE token_usage_ledger_v6 ({MIGRATION_6_LEDGER_DDL});
                 INSERT INTO token_usage_ledger_v6
                     (id, initiative_id, work_package_id, seat, session_id, harness, model,
                      input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                      context_peak_tokens, turns_count, source, updated_at)
                 SELECT id, initiative_id, work_package_id, seat, session_id, harness, model,
                        input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                        context_peak_tokens, turns_count, source, updated_at
                   FROM token_usage_ledger;
                 DROP TABLE token_usage_ledger;
                 ALTER TABLE token_usage_ledger_v6 RENAME TO token_usage_ledger;"
            ))?;
            conn.execute_batch(MIGRATION_6_LEDGER_INDEXES)?;
        }
    }
    Ok(())
}

fn apply_migration_7(conn: &Connection) -> Result<(), HubError> {
    for (table, column, ddl) in MIGRATION_7_COLUMNS {
        if !column_exists(conn, table, column)? {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {ddl};"))?;
        }
    }
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, HubError> {
    let exists: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        rusqlite::params![table],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

/// `Some(true)` when the column exists and is declared NOT NULL, `Some(false)`
/// when it exists and is nullable, `None` when the table or column is absent.
fn column_not_null(conn: &Connection, table: &str, column: &str) -> Result<Option<bool>, HubError> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column {
            let not_null: i64 = row.get(3)?;
            return Ok(Some(not_null != 0));
        }
    }
    Ok(None)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, HubError> {
    let mut statement = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn open(path: &Path) -> Result<Connection, HubError> {
    let mut conn = Connection::open(path)?;
    configure(&conn, true)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub(crate) fn open_in_memory() -> Result<Connection, HubError> {
    let mut conn = Connection::open_in_memory()?;
    configure(&conn, false)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Open a WAL reader. Readers never queue behind the single write connection;
/// `PRAGMA query_only` is a second guard on top of SQLite's read-only flag.
pub(crate) fn open_read_only(path: &Path) -> Result<Connection, HubError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    configure(&conn, false)?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::open;

    #[test]
    fn writer_connections_enable_performance_pragmas() {
        let directory = tempfile::tempdir().expect("tempdir");
        let conn = open(&directory.path().join("pragmas.sqlite3")).expect("open database");
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .expect("cache_size");
        let mmap_size: i64 = conn
            .query_row("PRAGMA mmap_size", [], |row| row.get(0))
            .expect("mmap_size");
        let temp_store: i64 = conn
            .query_row("PRAGMA temp_store", [], |row| row.get(0))
            .expect("temp_store");
        let journal_size_limit: i64 = conn
            .query_row("PRAGMA journal_size_limit", [], |row| row.get(0))
            .expect("journal_size_limit");
        let wal_autocheckpoint: i64 = conn
            .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
            .expect("wal_autocheckpoint");
        assert_eq!(cache_size, -65_536);
        assert_eq!(mmap_size, 268_435_456);
        assert_eq!(temp_store, 2, "MEMORY is encoded as 2");
        assert_eq!(journal_size_limit, 67_108_864);
        assert_eq!(wal_autocheckpoint, 1000);
    }
}
