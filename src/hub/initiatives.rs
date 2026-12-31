use std::path::Path;

use rusqlite::{TransactionBehavior, params};
use serde_json::json;

use super::wbs::all_dependencies_done;
use super::{
    Hub, INITIATIVE_COLUMNS, allocate_code, ensure_initiative_active, is_code_taken,
    is_globally_paused, load_initiative, load_work_package, now_millis, record_event,
    require_non_empty, validate_code,
};
use crate::error::HubError;
use crate::model::*;

impl Hub {
    pub fn create_initiative(&mut self, input: NewInitiative) -> Result<Initiative, HubError> {
        require_non_empty("title", &input.title)?;
        require_non_empty("repo_path", &input.repo_path)?;
        if !Path::new(&input.repo_path).is_dir() {
            return Err(HubError::Validation(format!(
                "repo_path must be an existing directory: {}",
                input.repo_path
            )));
        }
        require_non_empty("base_branch", &input.base_branch)?;
        let max_concurrency = input.max_concurrency.unwrap_or(self.config.max_concurrency);
        if max_concurrency == 0 {
            return Err(HubError::Validation(
                "max_concurrency must be greater than zero".into(),
            ));
        }

        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if is_globally_paused(&tx)? {
            return Err(HubError::GloballyPaused);
        }

        let code = match input.code {
            Some(code) => {
                validate_code("initiative", &code)?;
                if is_code_taken(&tx, "initiatives", &code)? {
                    return Err(HubError::DuplicateCode(code));
                }
                code
            }
            None => allocate_code(&tx, "initiatives", "REQ")?,
        };
        let integration_branch = match input.integration_branch {
            Some(branch) => {
                require_non_empty("integration_branch", &branch)?;
                branch
            }
            None => format!("hub/{code}"),
        };
        let now = now_millis();
        tx.execute(
            "INSERT INTO initiatives
                (code, title, repo_path, base_branch, integration_branch, blueprint_markdown,
                 blueprint_version, blueprint_locked, status, max_concurrency, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 0, ?7, ?8, ?9, ?9)",
            params![
                code,
                input.title,
                input.repo_path,
                input.base_branch,
                integration_branch,
                input.blueprint_markdown,
                InitiativeStatus::Active.as_str(),
                i64::from(max_concurrency),
                now
            ],
        )?;
        let initiative_id = tx.last_insert_rowid();
        let initiative = load_initiative(&tx, initiative_id)?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeCreated,
            Actor::Owner,
            None,
            json!({
                "code": initiative.code,
                "title": initiative.title,
                "blueprint_version": initiative.blueprint_version,
                "max_concurrency": initiative.max_concurrency,
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(initiative)
    }

    pub fn get_initiative(&self, initiative_id: i64) -> Result<Initiative, HubError> {
        load_initiative(&self.conn, initiative_id)
    }

    pub fn list_initiatives(&self) -> Result<Vec<Initiative>, HubError> {
        let sql = format!("SELECT {INITIATIVE_COLUMNS} FROM initiatives ORDER BY id");
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement.query_map([], |row| {
            let version: i64 = row.get(7)?;
            let max_concurrency: i64 = row.get(10)?;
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
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
            })
        })?;
        let mut initiatives = Vec::new();
        for row in rows {
            initiatives.push(row?);
        }
        Ok(initiatives)
    }

    /// Pre-lock the blueprint is editable by the architect only. Once locked,
    /// every seat is rejected; an owner resolution is the sole write path.
    pub fn update_blueprint(
        &mut self,
        initiative_id: i64,
        seat: Seat,
        blueprint_markdown: impl Into<String>,
    ) -> Result<Initiative, HubError> {
        let blueprint_markdown = blueprint_markdown.into();
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if initiative.blueprint_locked {
            return Err(HubError::BlueprintLocked { initiative_id });
        }
        if seat != Seat::Architect {
            return Err(HubError::Forbidden(
                "only the architect may update an unlocked blueprint".into(),
            ));
        }
        require_non_empty("blueprint_markdown", &blueprint_markdown)?;
        let new_version = initiative
            .blueprint_version
            .checked_add(1)
            .ok_or_else(|| HubError::Validation("blueprint_version overflow".into()))?;
        let now = now_millis();
        tx.execute(
            "UPDATE initiatives
             SET blueprint_markdown = ?1, blueprint_version = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                blueprint_markdown,
                i64::from(new_version),
                now,
                initiative_id
            ],
        )?;
        let updated = load_initiative(&tx, initiative_id)?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::BlueprintUpdated,
            Actor::from(seat),
            None,
            json!({
                "version": updated.blueprint_version,
                "via_decision": false,
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Locking the blueprint is also "锁定并进入调度": every DRAFT package
    /// becomes READY_FOR_DEV or BLOCKED_BY_DEP based on its dependencies.
    pub fn lock_blueprint(&mut self, initiative_id: i64) -> Result<Initiative, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if initiative.blueprint_locked {
            return Err(HubError::BlueprintAlreadyLocked { initiative_id });
        }
        require_non_empty("blueprint_markdown", &initiative.blueprint_markdown)?;
        let now = now_millis();
        tx.execute(
            "UPDATE initiatives SET blueprint_locked = 1, updated_at = ?1 WHERE id = ?2",
            params![now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::BlueprintLocked,
            Actor::Architect,
            None,
            json!({"version": initiative.blueprint_version}),
        )?);

        let draft_ids: Vec<i64> = {
            let mut statement = tx.prepare(
                "SELECT id FROM work_packages
                 WHERE initiative_id = ?1
                   AND (status = 'DRAFT' OR (status = 'PAUSED' AND paused_from = 'DRAFT'))
                 ORDER BY id",
            )?;
            let rows = statement.query_map(params![initiative_id], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        for package_id in draft_ids {
            let package = load_work_package(&tx, package_id)?;
            let target = if all_dependencies_done(&tx, package_id)? {
                WorkPackageStatus::ReadyForDev
            } else {
                WorkPackageStatus::BlockedByDep
            };
            if package.status == WorkPackageStatus::Draft {
                tx.execute(
                    "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
                    params![target.as_str(), now, package_id],
                )?;
                events.push(record_event(
                    &tx,
                    initiative_id,
                    Some(package_id),
                    TimelineEventType::WorkPackageStateChanged,
                    Actor::System,
                    None,
                    json!({
                        "from": WorkPackageStatus::Draft.as_str(),
                        "to": target.as_str(),
                        "reason": "blueprint_locked",
                    }),
                )?);
            } else {
                // A DRAFT paused before the lock still belongs to the locked
                // plan; its eventual restoration must be schedulable.
                tx.execute(
                    "UPDATE work_packages SET paused_from = ?1, updated_at = ?2 WHERE id = ?3",
                    params![target.as_str(), now, package_id],
                )?;
            }
        }
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Update an initiative's concurrency ceiling while it is ACTIVE or PAUSED.
    /// Lowering below currently occupied slots acts as a soft ceiling: running
    /// work packages keep executing, while new claims stay blocked until
    /// occupancy drops below the new limit.
    pub fn update_max_concurrency(
        &mut self,
        initiative_id: i64,
        max_concurrency: u32,
    ) -> Result<Initiative, HubError> {
        if max_concurrency == 0 {
            return Err(HubError::Validation(
                "max_concurrency must be greater than zero".into(),
            ));
        }
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        if matches!(
            initiative.status,
            InitiativeStatus::Completed | InitiativeStatus::Cancelled
        ) {
            return Err(HubError::Validation(format!(
                "initiative {} cannot update max_concurrency from state {}",
                initiative.code, initiative.status
            )));
        }
        if initiative.max_concurrency == max_concurrency {
            return Ok(initiative);
        }
        let now = now_millis();
        tx.execute(
            "UPDATE initiatives SET max_concurrency = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(max_concurrency), now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeConcurrencyUpdated,
            Actor::Owner,
            None,
            json!({
                "code": initiative.code,
                "from": initiative.max_concurrency,
                "to": max_concurrency,
            }),
        )?);
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }
}
