use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::config::HubConfig;
use crate::db;
use crate::error::HubError;
use crate::harness::{HarnessId, SeatPrefs};
use crate::model::*;
use crate::notifier::{NoopNotifier, Notifier};

mod control;
mod decisions;
mod delivery;
mod initiatives;
mod lifecycle;
mod sessions;
mod status;
pub(crate) mod usage;
mod wbs;
mod worktrees;
pub(crate) use sessions::TimelineEventJson;

/// Domain facade over one SQLite WAL connection.
pub struct Hub {
    pub(crate) conn: Connection,
    pub(crate) config: HubConfig,
    pub(crate) notifier: Arc<dyn Notifier>,
}

impl Hub {
    /// Open a file-backed database with WAL, foreign keys and migrations enabled.
    pub fn open(path: impl AsRef<Path>, config: HubConfig) -> Result<Self, HubError> {
        Self::open_with_notifier(path, config, Arc::new(NoopNotifier))
    }

    /// Open with the SPEC default thresholds.
    pub fn open_default(path: impl AsRef<Path>) -> Result<Self, HubError> {
        Self::open(path, HubConfig::default())
    }

    pub fn open_with_notifier(
        path: impl AsRef<Path>,
        mut config: HubConfig,
        notifier: Arc<dyn Notifier>,
    ) -> Result<Self, HubError> {
        config.validate()?;
        let conn = db::open(path.as_ref())?;
        apply_persisted_runtime_config(&conn, &mut config)?;
        Ok(Self {
            conn,
            config,
            notifier,
        })
    }

    /// In-memory SQLite for isolated tests. WAL is verified on file databases.
    pub fn in_memory(config: HubConfig) -> Result<Self, HubError> {
        Self::in_memory_with_notifier(config, Arc::new(NoopNotifier))
    }

    pub fn in_memory_with_notifier(
        mut config: HubConfig,
        notifier: Arc<dyn Notifier>,
    ) -> Result<Self, HubError> {
        config.validate()?;
        let conn = db::open_in_memory()?;
        apply_persisted_runtime_config(&conn, &mut config)?;
        Ok(Self {
            conn,
            config,
            notifier,
        })
    }

    /// Read-only facade for the server's WAL reader pool. Only read methods
    /// are meaningful on this instance; SQLite also enforces `query_only`.
    pub(crate) fn open_read_only(
        path: impl AsRef<Path>,
        config: HubConfig,
    ) -> Result<Self, HubError> {
        config.validate()?;
        let conn = db::open_read_only(path.as_ref())?;
        Ok(Self {
            conn,
            config,
            notifier: Arc::new(NoopNotifier),
        })
    }

    pub fn config(&self) -> &HubConfig {
        &self.config
    }

    /// Persist the runtime-editable handoff thresholds and update the
    /// in-memory config so `should_rotate_session` sees the change
    /// immediately. Returns the refreshed effective config.
    pub fn apply_runtime_config(
        &mut self,
        patch: &crate::config::RuntimeConfigPatch,
    ) -> Result<HubConfig, HubError> {
        let next = patch.apply(&self.config)?;
        let token = i64::try_from(next.handoff_token_threshold).map_err(|_| {
            HubError::Validation("handoff_token_threshold exceeds SQLite INTEGER range".into())
        })?;
        let round = i64::from(next.handoff_round_threshold);
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE hub_control
                SET handoff_token_threshold = ?1, handoff_round_threshold = ?2
              WHERE id = 1",
            params![token, round],
        )?;
        if changed != 1 {
            return Err(HubError::CorruptData(
                "hub_control singleton row is missing".into(),
            ));
        }
        tx.commit()?;
        self.config = next.clone();
        Ok(next)
    }

    /// Inspect the active SQLite connection pragmas and migration version.
    pub fn storage_info(&self) -> Result<StorageInfo, HubError> {
        let journal_mode: String = self
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        let foreign_keys: i64 = self
            .conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        let schema_version: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        Ok(StorageInfo {
            journal_mode: journal_mode.to_ascii_lowercase(),
            foreign_keys: foreign_keys != 0,
            schema_version: schema_version as u32,
        })
    }

    pub(crate) fn dispatch(&self, events: &[TimelineEvent]) {
        for event in events {
            self.notifier.notify(event);
        }
    }
}

/// Apply thresholds previously persisted through `PATCH /api/config` on top
/// of the startup-resolved config, so a restart keeps the DSH settings page
/// and `should_rotate_session` on one source of truth.
pub(crate) fn apply_persisted_runtime_config(
    conn: &Connection,
    config: &mut HubConfig,
) -> Result<(), HubError> {
    let row: Option<(Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT handoff_token_threshold, handoff_round_threshold
               FROM hub_control WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((token, round)) = row else {
        return Ok(());
    };
    if let Some(token) = token {
        let token = u64::try_from(token).map_err(|_| {
            HubError::CorruptData(format!(
                "persisted handoff_token_threshold is invalid: {token}"
            ))
        })?;
        if token == 0 {
            return Err(HubError::CorruptData(
                "persisted handoff_token_threshold must be greater than zero".into(),
            ));
        }
        config.handoff_token_threshold = token;
    }
    if let Some(round) = round {
        let round = u32::try_from(round).map_err(|_| {
            HubError::CorruptData(format!(
                "persisted handoff_round_threshold is invalid: {round}"
            ))
        })?;
        if round == 0 {
            return Err(HubError::CorruptData(
                "persisted handoff_round_threshold must be greater than zero".into(),
            ));
        }
        config.handoff_round_threshold = round;
    }
    Ok(())
}

pub(crate) fn ensure_initiative_active(initiative: &Initiative) -> Result<(), HubError> {
    match initiative.status {
        InitiativeStatus::Active => Ok(()),
        InitiativeStatus::Paused => Err(HubError::InitiativePaused {
            initiative_id: initiative.id,
        }),
        _ => Err(HubError::InitiativeNotActive {
            initiative_id: initiative.id,
        }),
    }
}

pub(crate) fn is_globally_paused(conn: &Connection) -> Result<bool, HubError> {
    let value: i64 = conn.query_row(
        "SELECT globally_paused FROM hub_control WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    Ok(value != 0)
}

pub(crate) fn set_globally_paused(conn: &Connection, paused: bool) -> Result<(), HubError> {
    let value = if paused { 1_i64 } else { 0_i64 };
    let changed = conn.execute(
        "UPDATE hub_control SET globally_paused = ?1 WHERE id = 1",
        params![value],
    )?;
    if changed != 1 {
        return Err(HubError::CorruptData(
            "hub_control singleton row is missing".into(),
        ));
    }
    Ok(())
}

pub(crate) fn require_non_empty(field: &str, value: &str) -> Result<(), HubError> {
    if value.trim().is_empty() {
        return Err(HubError::Validation(format!("{field} must not be empty")));
    }
    Ok(())
}

pub(crate) fn validate_code(kind: &str, code: &str) -> Result<(), HubError> {
    let valid = !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid {
        return Err(HubError::Validation(format!(
            "{kind} code must be 1-64 ASCII letters, digits, '-' or '_': {code:?}"
        )));
    }
    Ok(())
}

pub(crate) fn token_to_i64(token_used: u64) -> Result<i64, HubError> {
    i64::try_from(token_used)
        .map_err(|_| HubError::Validation("token_used exceeds SQLite INTEGER range".into()))
}

fn parse_json_column<T: DeserializeOwned>(index: usize, raw: &str) -> rusqlite::Result<T> {
    serde_json::from_str(raw).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

const INITIATIVE_COLUMNS: &str = "id, code, title, repo_path, base_branch, integration_branch, \
    blueprint_markdown, blueprint_version, blueprint_locked, status, max_concurrency, \
    profile_id, profile_name, architect_harness, delivery_harnesses, created_at, updated_at";

fn corrupt_text_column(index: usize, message: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message.into(),
        )),
    )
}

pub(crate) fn map_initiative_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Initiative> {
    let version: i64 = row.get(7)?;
    let max_concurrency: i64 = row.get(10)?;
    let architect_raw: Option<String> = row.get(13)?;
    let architect_harness = architect_raw
        .map(|raw| {
            HarnessId::parse(raw.trim())
                .ok_or_else(|| corrupt_text_column(13, format!("unknown harness id: {raw}")))
        })
        .transpose()?;
    let delivery_raw: Option<String> = row.get(14)?;
    let delivery_harnesses = delivery_raw
        .map(|raw| {
            serde_json::from_str::<Vec<HarnessId>>(&raw).map_err(|error| {
                corrupt_text_column(14, format!("invalid delivery_harnesses JSON: {error}"))
            })
        })
        .transpose()?;
    Ok(Initiative {
        id: row.get(0)?,
        code: row.get(1)?,
        title: row.get(2)?,
        repo_path: row.get(3)?,
        base_branch: row.get(4)?,
        integration_branch: row.get(5)?,
        blueprint_markdown: row.get(6)?,
        blueprint_version: version as u32,
        blueprint_locked: row.get(8)?,
        status: row.get(9)?,
        max_concurrency: max_concurrency as u32,
        profile_id: row.get(11)?,
        profile_name: row.get(12)?,
        architect_harness,
        delivery_harnesses,
        main_merge_status: None,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

/// Serialize the delivery allow-list into its nullable TEXT column: legacy
/// `None` stays SQL NULL, while `Some` is a JSON array of harness ids.
pub(crate) fn delivery_harnesses_to_db(
    harnesses: Option<&[HarnessId]>,
) -> Result<Option<String>, HubError> {
    harnesses
        .map(|list| {
            serde_json::to_string(list)
                .map_err(|error| HubError::Serialization(error.to_string()))
        })
        .transpose()
}

/// Deduplicate an allowed delivery-seat list while keeping order; an empty
/// list is rejected instead of silently turning into an unrestricted route.
pub(crate) fn normalize_delivery_harnesses(
    harnesses: Vec<HarnessId>,
) -> Result<Vec<HarnessId>, HubError> {
    let normalized = SeatPrefs::normalize_tech_leads(harnesses);
    if normalized.is_empty() {
        return Err(HubError::Validation(
            "delivery_harnesses must contain at least one harness".into(),
        ));
    }
    Ok(normalized)
}

pub(crate) fn load_initiative(
    conn: &Connection,
    initiative_id: i64,
) -> Result<Initiative, HubError> {
    let sql = format!("SELECT {INITIATIVE_COLUMNS} FROM initiatives WHERE id = ?1");
    conn.prepare_cached(&sql)?
        .query_row(params![initiative_id], map_initiative_row)
        .optional()?
        .ok_or_else(|| HubError::NotFound {
            entity: "initiative",
            id: initiative_id.to_string(),
        })
}

const WORK_PACKAGE_COLUMNS: &str = "id, code, initiative_id, title, description, scope, non_goals, \
    verify_cmd, is_high_risk, high_risk_released, status, paused_from, blocked_from, review_round, \
    gate_failures, conflict_retries, worktree_path, branch_name, last_heartbeat_at, created_at, updated_at, \
    architect_interventions, claimed_harness";

pub(crate) fn load_work_package(
    conn: &Connection,
    work_package_id: i64,
) -> Result<WorkPackage, HubError> {
    let sql = format!("SELECT {WORK_PACKAGE_COLUMNS} FROM work_packages WHERE id = ?1");
    let mut package = conn
        .prepare_cached(&sql)?
        .query_row(params![work_package_id], map_work_package_row)
        .optional()?
        .ok_or_else(|| HubError::NotFound {
            entity: "work package",
            id: work_package_id.to_string(),
        })?;
    package.depends_on = load_dependency_codes(conn, work_package_id)?;
    Ok(package)
}

fn map_work_package_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkPackage> {
    let review_round: i64 = row.get(13)?;
    let gate_failures: i64 = row.get(14)?;
    let conflict_retries: i64 = row.get(15)?;
    Ok(WorkPackage {
        id: row.get(0)?,
        code: row.get(1)?,
        initiative_id: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        scope: row.get(5)?,
        non_goals: row.get(6)?,
        verify_cmd: row.get(7)?,
        is_high_risk: row.get(8)?,
        high_risk_released: row.get(9)?,
        status: row.get(10)?,
        paused_from: row.get(11)?,
        blocked_from: row.get(12)?,
        review_round: review_round as u32,
        gate_failures: gate_failures as u32,
        conflict_retries: conflict_retries as u32,
        worktree_path: row.get(16)?,
        branch_name: row.get(17)?,
        last_heartbeat_at: row.get(18)?,
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
        architect_interventions: {
            let value: i64 = row.get(21)?;
            value as u32
        },
        claimed_harness: row.get(22)?,
        depends_on: Vec::new(),
    })
}

fn load_dependency_codes(conn: &Connection, work_package_id: i64) -> Result<Vec<String>, HubError> {
    let mut statement = conn.prepare_cached(
        "SELECT dep.code
         FROM work_package_deps edge
         JOIN work_packages dep ON dep.id = edge.depends_on_id
         WHERE edge.work_package_id = ?1
         ORDER BY dep.code",
    )?;
    let rows = statement.query_map(params![work_package_id], |row| row.get::<_, String>(0))?;
    let mut codes = Vec::new();
    for row in rows {
        codes.push(row?);
    }
    Ok(codes)
}

fn attach_dependency_codes(
    conn: &Connection,
    packages: &mut [WorkPackage],
    initiative_id: Option<i64>,
) -> Result<(), HubError> {
    if packages.is_empty() {
        return Ok(());
    }
    let mut dependencies: HashMap<i64, Vec<String>> = HashMap::new();
    match initiative_id {
        Some(initiative_id) => {
            let mut statement = conn.prepare_cached(
                "SELECT edge.work_package_id, dep.code
                 FROM work_package_deps edge
                 JOIN work_packages owner ON owner.id = edge.work_package_id
                 JOIN work_packages dep ON dep.id = edge.depends_on_id
                 WHERE owner.initiative_id = ?1
                 ORDER BY edge.work_package_id, dep.code",
            )?;
            let rows = statement.query_map(params![initiative_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (package_id, code) = row?;
                dependencies.entry(package_id).or_default().push(code);
            }
        }
        None => {
            let mut statement = conn.prepare_cached(
                "SELECT edge.work_package_id, dep.code
                 FROM work_package_deps edge
                 JOIN work_packages dep ON dep.id = edge.depends_on_id
                 ORDER BY edge.work_package_id, dep.code",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (package_id, code) = row?;
                dependencies.entry(package_id).or_default().push(code);
            }
        }
    }
    for package in packages {
        if let Some(codes) = dependencies.remove(&package.id) {
            package.depends_on = codes;
        }
    }
    Ok(())
}

pub(crate) fn load_work_packages_for_initiative(
    conn: &Connection,
    initiative_id: i64,
) -> Result<Vec<WorkPackage>, HubError> {
    // Preserve the historical NotFound contract for an absent initiative
    // without spending a third statement. An existing-but-empty initiative
    // contributes one marker row to the same batch SELECT.
    let null_package_columns = "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, \
        NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL";
    let sql = format!(
        "SELECT {WORK_PACKAGE_COLUMNS}, 0 AS existence_marker
           FROM work_packages WHERE initiative_id = ?1
         UNION ALL
         SELECT {null_package_columns}, 1 AS existence_marker
           FROM initiatives
          WHERE id = ?1
            AND NOT EXISTS (
                SELECT 1 FROM work_packages WHERE initiative_id = ?1
            )
         ORDER BY id"
    );
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map(params![initiative_id], |row| {
        let marker: i64 = row.get(23)?;
        if marker == 1 {
            Ok(None)
        } else {
            map_work_package_row(row).map(Some)
        }
    })?;
    let mut packages = Vec::new();
    let mut initiative_exists = false;
    for row in rows {
        match row? {
            Some(package) => packages.push(package),
            None => initiative_exists = true,
        }
    }
    if packages.is_empty() && !initiative_exists {
        return Err(HubError::NotFound {
            entity: "initiative",
            id: initiative_id.to_string(),
        });
    }
    attach_dependency_codes(conn, &mut packages, Some(initiative_id))?;
    Ok(packages)
}

pub(crate) fn load_all_work_packages(conn: &Connection) -> Result<Vec<WorkPackage>, HubError> {
    let sql = format!("SELECT {WORK_PACKAGE_COLUMNS} FROM work_packages ORDER BY id");
    let mut statement = conn.prepare_cached(&sql)?;
    let rows = statement.query_map([], map_work_package_row)?;
    let mut packages = Vec::new();
    for row in rows {
        packages.push(row?);
    }
    attach_dependency_codes(conn, &mut packages, None)?;
    Ok(packages)
}

const DECISION_COLUMNS: &str = "id, code, work_package_id, kind, background, options, \
    architect_advice, status, resolution_action, resolution_comment, created_at, resolved_at, \
    recommended_action, owner_tier, trigger_source, resolved_by, escalated_from_tier, escalated_at, \
    human_brief, raw_evidence";

pub(crate) fn load_decision(conn: &Connection, decision_id: i64) -> Result<Decision, HubError> {
    let sql = format!("SELECT {DECISION_COLUMNS} FROM decisions WHERE id = ?1");
    conn.prepare_cached(&sql)?
        .query_row(params![decision_id], map_decision_row)
        .optional()?
        .ok_or_else(|| HubError::NotFound {
            entity: "decision",
            id: decision_id.to_string(),
        })
}

pub(crate) fn map_decision_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Decision> {
    let options_raw: String = row.get(5)?;
    let human_brief_raw: Option<String> = row.get(18)?;
    let human_brief = match human_brief_raw {
        Some(raw) => Some(parse_json_column(18, &raw)?),
        None => None,
    };
    Ok(Decision {
        id: row.get(0)?,
        code: row.get(1)?,
        work_package_id: row.get(2)?,
        kind: row.get(3)?,
        background: row.get(4)?,
        options: parse_json_column(5, &options_raw)?,
        architect_advice: row.get(6)?,
        status: row.get(7)?,
        resolution_action: row.get(8)?,
        resolution_comment: row.get(9)?,
        created_at: row.get(10)?,
        resolved_at: row.get(11)?,
        recommended_action: row.get(12)?,
        owner_tier: row.get(13)?,
        trigger_source: row.get(14)?,
        resolved_by: row.get(15)?,
        escalated_from_tier: row.get(16)?,
        escalated_at: row.get(17)?,
        human_brief,
        raw_evidence: row.get(19)?,
    })
}

const SESSION_COLUMNS: &str = "work_package_id, seq, harness, session_id, seat, status, \
    token_used, rounds_in_session, started_at, ended_at";

pub(crate) fn load_session(
    conn: &Connection,
    work_package_id: i64,
    session_id: &str,
) -> Result<SessionRecord, HubError> {
    let sql = format!(
        "SELECT {SESSION_COLUMNS} FROM session_chain WHERE work_package_id = ?1 AND session_id = ?2"
    );
    conn.query_row(&sql, params![work_package_id, session_id], map_session_row)
        .optional()?
        .ok_or_else(|| HubError::SessionNotFound {
            work_package_id,
            session_id: session_id.to_owned(),
        })
}

pub(crate) fn map_session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    let seq: i64 = row.get(1)?;
    let token_used: i64 = row.get(6)?;
    let rounds: i64 = row.get(7)?;
    Ok(SessionRecord {
        work_package_id: row.get(0)?,
        seq: seq as u32,
        harness: row.get(2)?,
        session_id: row.get(3)?,
        seat: row.get(4)?,
        status: row.get(5)?,
        token_used: token_used as u64,
        rounds_in_session: rounds as u32,
        started_at: row.get(8)?,
        ended_at: row.get(9)?,
    })
}

const HANDOFF_COLUMNS: &str = "id, work_package_id, source_session_id, version, progress_summary, \
    changed_files, key_decisions, remaining_risks, next_actions, created_at";

fn map_handoff_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Handoff> {
    let version: i64 = row.get(3)?;
    let changed_raw: String = row.get(5)?;
    Ok(Handoff {
        id: row.get(0)?,
        work_package_id: row.get(1)?,
        source_session_id: row.get(2)?,
        version: version as u32,
        progress_summary: row.get(4)?,
        changed_files: parse_json_column(5, &changed_raw)?,
        key_decisions: row.get(6)?,
        remaining_risks: row.get(7)?,
        next_actions: row.get(8)?,
        created_at: row.get(9)?,
    })
}

pub(crate) fn load_handoff(conn: &Connection, handoff_id: i64) -> Result<Handoff, HubError> {
    let sql = format!("SELECT {HANDOFF_COLUMNS} FROM handoffs WHERE id = ?1");
    conn.query_row(&sql, params![handoff_id], map_handoff_row)
        .optional()?
        .ok_or_else(|| HubError::NotFound {
            entity: "handoff",
            id: handoff_id.to_string(),
        })
}

fn code_exists(conn: &Connection, table: &str, code: &str) -> Result<bool, HubError> {
    let sql = match table {
        "initiatives" => "SELECT EXISTS(SELECT 1 FROM initiatives WHERE code = ?1)",
        "work_packages" => "SELECT EXISTS(SELECT 1 FROM work_packages WHERE code = ?1)",
        "decisions" => "SELECT EXISTS(SELECT 1 FROM decisions WHERE code = ?1)",
        _ => {
            return Err(HubError::Validation(format!(
                "unsupported code table: {table}"
            )));
        }
    };
    let exists: i64 = conn
        .prepare_cached(sql)?
        .query_row(params![code], |row| row.get(0))?;
    Ok(exists != 0)
}

fn scan_max_code_number(conn: &Connection, table: &str, prefix: &str) -> Result<u64, HubError> {
    let sql = match table {
        "initiatives" => "SELECT code FROM initiatives",
        "work_packages" => "SELECT code FROM work_packages",
        "decisions" => "SELECT code FROM decisions",
        _ => {
            return Err(HubError::Validation(format!(
                "unsupported code table: {table}"
            )));
        }
    };
    let prefix_with_dash = format!("{prefix}-");
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut max = 0_u64;
    for row in rows {
        let code = row?;
        let Some(suffix) = code.strip_prefix(&prefix_with_dash) else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if let Ok(number) = suffix.parse::<u64>() {
            max = max.max(number);
        }
    }
    Ok(max)
}

pub(crate) fn next_code_number(
    conn: &Connection,
    table: &str,
    prefix: &str,
) -> Result<u64, HubError> {
    let key = format!("{table}:{prefix}");
    let stored: Option<i64> = conn
        .prepare_cached("SELECT next_value FROM code_sequences WHERE name = ?1")?
        .query_row(params![&key], |row| row.get(0))
        .optional()?;
    let mut next = match stored {
        Some(value) if value >= 1 => value as u64,
        _ => scan_max_code_number(conn, table, prefix)?
            .checked_add(1)
            .ok_or_else(|| HubError::Validation("code sequence overflow".into()))?,
    };
    // The INSERT triggers keep `next_value` synced even for manual SQL inserts.
    // This probe is the fallback for a deleted/stale sequence row or a manual
    // insert performed while triggers were disabled: rescan only on collision.
    loop {
        let candidate = format!("{prefix}-{next:03}");
        if !code_exists(conn, table, &candidate)? {
            break;
        }
        next = scan_max_code_number(conn, table, prefix)?
            .checked_add(1)
            .ok_or_else(|| HubError::Validation("code sequence overflow".into()))?;
    }
    let following = next
        .checked_add(1)
        .ok_or_else(|| HubError::Validation("code sequence overflow".into()))?;
    let following = i64::try_from(following)
        .map_err(|_| HubError::Validation("code sequence overflow".into()))?;
    conn.prepare_cached(
        "INSERT INTO code_sequences (name, next_value) VALUES (?1, ?2)
         ON CONFLICT(name) DO UPDATE SET next_value = excluded.next_value",
    )?
    .execute(params![&key, following])?;
    Ok(next)
}

pub(crate) fn allocate_code(
    conn: &Connection,
    table: &str,
    prefix: &str,
) -> Result<String, HubError> {
    let next = next_code_number(conn, table, prefix)?;
    Ok(format!("{prefix}-{next:03}"))
}

pub(crate) fn is_code_taken(conn: &Connection, table: &str, code: &str) -> Result<bool, HubError> {
    code_exists(conn, table, code)
}

pub(crate) fn active_session_id(
    conn: &Connection,
    work_package_id: i64,
    seat: Seat,
) -> Result<Option<String>, HubError> {
    conn.query_row(
        "SELECT session_id FROM session_chain
         WHERE work_package_id = ?1 AND seat = ?2 AND status = 'ACTIVE'
         LIMIT 1",
        params![work_package_id, seat.as_str()],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(HubError::from)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_event(
    conn: &Connection,
    initiative_id: i64,
    work_package_id: Option<i64>,
    event_type: TimelineEventType,
    actor: Actor,
    session_id: Option<&str>,
    payload: Value,
) -> Result<TimelineEvent, HubError> {
    let created_at = now_millis();
    let payload_text = serde_json::to_string(&payload)
        .map_err(|error| HubError::Serialization(error.to_string()))?;
    conn.execute(
        "INSERT INTO timeline_events
            (initiative_id, work_package_id, event_type, actor, session_id, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            initiative_id,
            work_package_id,
            event_type.as_str(),
            actor.as_str(),
            session_id,
            payload_text,
            created_at
        ],
    )?;
    Ok(TimelineEvent {
        id: conn.last_insert_rowid(),
        initiative_id,
        work_package_id,
        event_type,
        actor,
        session_id: session_id.map(str::to_owned),
        payload,
        created_at,
    })
}

pub(crate) fn count_delivery_slots(conn: &Connection, initiative_id: i64) -> Result<u32, HubError> {
    let count: i64 = conn
        .prepare_cached(
            "SELECT COUNT(*) FROM work_packages
             WHERE initiative_id = ?1
               AND (
                 status IN ('IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING')
                 OR (status = 'BLOCKED_ON_HUMAN' AND blocked_from IN
                     ('IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING'))
                 OR (status = 'PAUSED' AND (
                     paused_from IN ('IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING')
                     OR (paused_from = 'BLOCKED_ON_HUMAN' AND blocked_from IN
                         ('IN_DEV', 'GATE_CHECKING', 'IN_REVIEW', 'MERGING'))
                 ))
               )",
        )?
        .query_row(params![initiative_id], |row| row.get(0))?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod query_tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    use super::*;

    fn capture_selects(hub: &mut Hub) -> Arc<StdMutex<Vec<String>>> {
        let statements = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&statements);
        hub.conn
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(statement, sql) = event {
                        let expanded = statement.expanded_sql().unwrap_or_else(|| sql.to_owned());
                        if expanded
                            .trim_start()
                            .to_ascii_uppercase()
                            .starts_with("SELECT")
                        {
                            sink.lock().expect("trace lock").push(expanded);
                        }
                    }
                }),
            )
            .expect("install SQL trace");
        statements
    }

    fn explain(conn: &Connection, sql: &str) -> String {
        let mut statement = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare query plan");
        let rows = statement
            .query_map([], |row| row.get::<_, String>(3))
            .expect("explain query");
        rows.map(|row| row.expect("plan row"))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn batch_loaders_and_decision_filter_use_expected_query_counts() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut hub = Hub::open(
            directory.path().join("performance.sqlite3"),
            HubConfig::default(),
        )
        .expect("open hub");
        let mut input = NewInitiative::new(
            "performance fixture",
            directory.path().to_string_lossy(),
            "main",
            "# performance fixture",
        );
        input.code = Some("REQ-PERF".into());
        let initiative = hub.create_initiative(input).expect("initiative");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let mut dependent = NewWorkPackage::coded("WP-P2", "dependent package");
        dependent.depends_on = vec!["WP-P1".into()];
        let packages = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("WP-P1", "first package"), dependent],
            )
            .expect("packages");
        assert_eq!(packages[1].depends_on, vec!["WP-P1"]);
        hub.claim_work_package(packages[0].id)
            .expect("claim first package");
        let decision = hub
            .report_execution_anomaly(packages[0].id, AnomalyKind::Error, "query fixture")
            .expect("decision");

        let selects = capture_selects(&mut hub);
        selects.lock().unwrap().clear();
        let all = hub.list_all_work_packages().expect("all packages");
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].depends_on, vec!["WP-P1"]);
        assert_eq!(
            selects.lock().unwrap().len(),
            2,
            "unfiltered package list must be two batch queries"
        );

        selects.lock().unwrap().clear();
        let initiative_packages = hub
            .list_work_packages(initiative.id)
            .expect("initiative packages");
        assert_eq!(initiative_packages.len(), 2);
        assert_eq!(initiative_packages[1].depends_on, vec!["WP-P1"]);
        assert_eq!(
            selects.lock().unwrap().len(),
            2,
            "initiative package list must be two batch queries"
        );

        for (package_filter, status_filter) in [
            (None, None),
            (None, Some(DecisionStatus::Open)),
            (Some(packages[0].id), None),
            (Some(packages[0].id), Some(DecisionStatus::Open)),
        ] {
            selects.lock().unwrap().clear();
            let decisions = hub
                .list_decisions(package_filter, status_filter)
                .expect("list decisions");
            assert_eq!(decisions.len(), 1);
            assert_eq!(decisions[0].id, decision.id);
            let sql = selects.lock().unwrap().clone();
            assert_eq!(
                sql.len(),
                1,
                "list_decisions must execute one SELECT: {sql:?}"
            );
            let plan = explain(&hub.conn, &sql[0]);
            assert!(
                !plan.to_ascii_uppercase().contains("SCAN DECISIONS"),
                "unexpected full table scan: {sql:?} -> {plan}"
            );
            assert!(
                !plan
                    .to_ascii_uppercase()
                    .contains("TEMP B-TREE FOR GROUP BY"),
                "unexpected temp B-tree: {sql:?} -> {plan}"
            );
            if status_filter.is_some() && package_filter.is_none() {
                assert!(
                    plan.contains("idx_decisions_status"),
                    "status filter must use the new index: {sql:?} -> {plan}"
                );
            }
        }

        selects.lock().unwrap().clear();
        let occupied = count_delivery_slots(&hub.conn, initiative.id).expect("occupied slots");
        assert_eq!(occupied, 1);
        assert_eq!(
            selects.lock().unwrap().len(),
            1,
            "slot count is one COUNT(*)"
        );
        assert!(
            selects.lock().unwrap()[0]
                .to_ascii_uppercase()
                .contains("COUNT(*)"),
            "slot count must not load packages"
        );
    }

    #[test]
    fn heartbeat_fast_path_is_one_update_and_does_not_load_packages_first() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut hub = Hub::open(
            directory.path().join("heartbeat.sqlite3"),
            HubConfig::default(),
        )
        .expect("open hub");
        let mut input = NewInitiative::new(
            "heartbeat fixture",
            directory.path().to_string_lossy(),
            "main",
            "# heartbeat fixture",
        );
        input.code = Some("REQ-HEARTBEAT".into());
        let initiative = hub.create_initiative(input).expect("initiative");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let package = hub
            .create_work_packages(
                initiative.id,
                vec![NewWorkPackage::coded("WP-HEARTBEAT", "heartbeat package")],
            )
            .expect("package")
            .remove(0);
        hub.claim_work_package(package.id).expect("claim");

        let statements = Arc::new(StdMutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&statements);
        hub.conn
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        sink.lock().unwrap().push(sql.to_owned());
                    }
                }),
            )
            .expect("install trace");
        hub.record_heartbeat(package.id).expect("heartbeat");
        let statements = statements.lock().unwrap();
        let updates = statements
            .iter()
            .filter(|sql| sql.trim_start().to_ascii_uppercase().starts_with("UPDATE"))
            .count();
        assert_eq!(updates, 1, "heartbeat should be one UPDATE: {statements:?}");
        let selects = statements
            .iter()
            .filter(|sql| sql.trim_start().to_ascii_uppercase().starts_with("SELECT"))
            .count();
        assert!(
            selects <= 2,
            "heartbeat returned package should load only the package + deps: {statements:?}"
        );
    }

    #[test]
    fn auto_code_uses_sequence_without_scanning_and_manual_inserts_resync_it() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut hub = Hub::open(
            directory.path().join("code-sequences.sqlite3"),
            HubConfig::default(),
        )
        .expect("open hub");
        let mut input = NewInitiative::new(
            "sequence fixture",
            directory.path().to_string_lossy(),
            "main",
            "# sequence fixture",
        );
        input.code = Some("REQ-SEQ".into());
        let initiative = hub.create_initiative(input).expect("initiative");
        hub.lock_blueprint(initiative.id).expect("lock blueprint");
        let selects = capture_selects(&mut hub);

        let first = hub
            .create_work_packages(initiative.id, vec![NewWorkPackage::new("first")])
            .expect("first package")
            .remove(0);
        assert_eq!(first.code, "WP-001");
        // The very first allocation seeds an empty sequence table with one
        // fallback scan. Every later allocation must use code_sequences.
        selects.lock().unwrap().clear();
        let second = hub
            .create_work_packages(initiative.id, vec![NewWorkPackage::new("second")])
            .expect("second package")
            .remove(0);
        assert_eq!(second.code, "WP-002");
        let traced = selects.lock().unwrap().clone();
        assert!(
            !traced.iter().any(|sql| sql
                .to_ascii_uppercase()
                .contains("SELECT CODE FROM WORK_PACKAGES")),
            "normal auto-code path must not scan the code column: {traced:?}"
        );
        assert!(
            traced.iter().any(|sql| sql.contains("FROM code_sequences")),
            "allocator must consult code_sequences: {traced:?}"
        );
        let next_value: i64 = hub
            .conn
            .query_row(
                "SELECT next_value FROM code_sequences WHERE name = 'work_packages:WP'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next_value, 3);

        // A direct SQL insert bypasses the application allocator. The v4
        // trigger keeps the sequence in sync for the next automatic code.
        hub.conn
            .execute(
                "INSERT INTO work_packages
                    (code, initiative_id, title, description, scope, non_goals, status, created_at, updated_at)
                 VALUES ('WP-099', ?1, 'manual', '', '', '', 'DRAFT', 0, 0)",
                params![initiative.id],
            )
            .expect("manual insert");
        let next_value: i64 = hub
            .conn
            .query_row(
                "SELECT next_value FROM code_sequences WHERE name = 'work_packages:WP'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(next_value, 100);
        selects.lock().unwrap().clear();
        let after_manual = hub
            .create_work_packages(initiative.id, vec![NewWorkPackage::new("after manual")])
            .expect("package after manual insert")
            .remove(0);
        assert_eq!(after_manual.code, "WP-100");
        let traced = selects.lock().unwrap().clone();
        assert!(
            !traced.iter().any(|sql| sql
                .to_ascii_uppercase()
                .contains("SELECT CODE FROM WORK_PACKAGES")),
            "synced sequence must not trigger the full-scan fallback: {traced:?}"
        );
    }
}
