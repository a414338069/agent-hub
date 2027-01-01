use std::path::Path;

use rusqlite::{TransactionBehavior, params};
use serde_json::json;

use super::wbs::all_dependencies_done;
use super::{
    Hub, INITIATIVE_COLUMNS, allocate_code, delivery_harnesses_to_db, ensure_initiative_active,
    is_code_taken, is_globally_paused, load_initiative, load_work_package, map_initiative_row,
    normalize_delivery_harnesses, now_millis, record_event, require_non_empty, validate_code,
};
use crate::error::HubError;
use crate::harness::{HarnessId, WorkflowProfile};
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
        let profile_id = input
            .profile_id
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let profile_name = input
            .profile_name
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let delivery_harnesses = match input.delivery_harnesses {
            Some(list) => Some(normalize_delivery_harnesses(list)?),
            None => None,
        };
        let delivery_harnesses_text = delivery_harnesses_to_db(delivery_harnesses.as_deref())?;
        let architect_harness = input.architect_harness;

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
                 blueprint_version, blueprint_locked, status, max_concurrency,
                 profile_id, profile_name, architect_harness, delivery_harnesses,
                 created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 0, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
            params![
                code,
                input.title,
                input.repo_path,
                input.base_branch,
                integration_branch,
                input.blueprint_markdown,
                InitiativeStatus::Active.as_str(),
                i64::from(max_concurrency),
                profile_id,
                profile_name,
                architect_harness.map(|harness| harness.as_str()),
                delivery_harnesses_text,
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
                "profile_id": initiative.profile_id,
                "profile_name": initiative.profile_name,
                "architect_harness": initiative.architect_harness,
                "delivery_harnesses": initiative.delivery_harnesses,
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
        let rows = statement.query_map([], map_initiative_row)?;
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

    /// Replace an initiative's workflow-profile snapshot and/or allowed
    /// delivery-seat list while it is ACTIVE or PAUSED. The profile is already
    /// resolved by the caller (id or name lookup against harness preferences)
    /// so the Hub stores the exact snapshot. An explicit `delivery_harnesses`
    /// list overrides the profile's own delivery list.
    pub fn update_initiative_routing(
        &mut self,
        initiative_id: i64,
        profile: Option<WorkflowProfile>,
        delivery_harnesses: Option<Vec<HarnessId>>,
    ) -> Result<Initiative, HubError> {
        if profile.is_none() && delivery_harnesses.is_none() {
            return Err(HubError::Validation(
                "profile_id or delivery_harnesses is required".into(),
            ));
        }
        let delivery_override = delivery_harnesses
            .map(normalize_delivery_harnesses)
            .transpose()?;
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
                "initiative {} cannot update routing from state {}",
                initiative.code, initiative.status
            )));
        }
        let (profile_id, profile_name, architect_harness, next_delivery_harnesses) = match profile {
            Some(profile) => {
                let delivery = match delivery_override {
                    Some(list) => Some(list),
                    None => Some(normalize_delivery_harnesses(profile.delivery_harnesses)?),
                };
                (
                    Some(profile.id.trim().to_owned()).filter(|value| !value.is_empty()),
                    Some(profile.name.trim().to_owned()).filter(|value| !value.is_empty()),
                    Some(profile.architect_harness),
                    delivery,
                )
            }
            None => (
                initiative.profile_id.clone(),
                initiative.profile_name.clone(),
                initiative.architect_harness,
                delivery_override,
            ),
        };
        if profile_id == initiative.profile_id
            && profile_name == initiative.profile_name
            && architect_harness == initiative.architect_harness
            && next_delivery_harnesses == initiative.delivery_harnesses
        {
            return Ok(initiative);
        }
        let delivery_text = delivery_harnesses_to_db(next_delivery_harnesses.as_deref())?;
        let now = now_millis();
        tx.execute(
            "UPDATE initiatives
             SET profile_id = ?1, profile_name = ?2, architect_harness = ?3,
                 delivery_harnesses = ?4, updated_at = ?5
             WHERE id = ?6",
            params![
                profile_id,
                profile_name,
                architect_harness.map(|harness| harness.as_str()),
                delivery_text,
                now,
                initiative_id
            ],
        )?;
        let updated = load_initiative(&tx, initiative_id)?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeRoutingUpdated,
            Actor::Owner,
            None,
            json!({
                "code": initiative.code,
                "profile_id": updated.profile_id,
                "profile_name": updated.profile_name,
                "architect_harness": updated.architect_harness,
                "delivery_harnesses": updated.delivery_harnesses,
                "previous": {
                    "profile_id": initiative.profile_id,
                    "profile_name": initiative.profile_name,
                    "architect_harness": initiative.architect_harness,
                    "delivery_harnesses": initiative.delivery_harnesses,
                },
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }
}
