use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

use super::wbs::unlock_eligible_dependents;
use super::{
    Hub, ensure_initiative_active, is_globally_paused, load_initiative, load_work_package,
    load_work_packages_for_initiative, now_millis, record_event, set_globally_paused,
};
use crate::error::HubError;
use crate::model::*;

/// Whether the latest pause recorded for this package was the batch freeze
/// issued by [`Hub::pause_initiative`]. This lets an initiative resume restore
/// only packages frozen by that stop and leave independently paused packages
/// untouched across restarts without adding non-audit state to the schema.
fn was_paused_by_initiative(conn: &Connection, work_package_id: i64) -> Result<bool, HubError> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload FROM timeline_events
             WHERE work_package_id = ?1 AND event_type = 'work_package_paused'
             ORDER BY id DESC LIMIT 1",
            params![work_package_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(payload
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .is_some_and(|value| {
            value.get("reason").and_then(serde_json::Value::as_str) == Some("initiative_paused")
        }))
}

impl Hub {
    /// Single-package emergency stop. The pre-pause state is preserved in
    /// `paused_from` and restored verbatim by [`Hub::resume_work_package`].
    /// Repeating pause on an already paused package is a no-op.
    pub fn pause_work_package(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        load_initiative(&tx, package.initiative_id)?;
        if package.status == WorkPackageStatus::Paused {
            tx.commit()?;
            return Ok(package);
        }
        if matches!(
            package.status,
            WorkPackageStatus::Done | WorkPackageStatus::Cancelled
        ) {
            return Err(HubError::PauseNotAllowed {
                work_package_id,
                status: package.status,
            });
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, paused_from = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::Paused.as_str(),
                package.status.as_str(),
                now,
                work_package_id
            ],
        )?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(work_package_id),
            TimelineEventType::WorkPackagePaused,
            Actor::Owner,
            None,
            json!({
                "from": package.status.as_str(),
                "to": WorkPackageStatus::Paused.as_str(),
            }),
        )?);
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Restore a single package. A globally paused initiative must be resumed
    /// first; an independently paused package stays paused across a global
    /// resume and still needs this call.
    pub fn resume_work_package(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status != WorkPackageStatus::Paused {
            return Err(HubError::NotPaused { work_package_id });
        }
        let paused_from = package.paused_from.ok_or_else(|| {
            HubError::CorruptData(format!(
                "PAUSED work package {work_package_id} has no paused_from"
            ))
        })?;
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, paused_from = NULL, updated_at = ?2
             WHERE id = ?3",
            params![paused_from.as_str(), now, work_package_id],
        )?;
        if paused_from == WorkPackageStatus::InDev {
            tx.execute(
                "UPDATE work_packages SET last_heartbeat_at = ?1 WHERE id = ?2",
                params![now, work_package_id],
            )?;
        }
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::WorkPackageResumed,
            Actor::Owner,
            None,
            json!({
                "from": WorkPackageStatus::Paused.as_str(),
                "to": paused_from.as_str(),
            }),
        )?);
        // A BLOCKED_BY_DEP package paused before its prerequisites finished
        // must still unlock once it is restored and all prerequisites are DONE.
        if paused_from == WorkPackageStatus::BlockedByDep {
            unlock_eligible_dependents(&tx, initiative.id, Actor::System, &mut events)?;
        }
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Single-initiative emergency stop. The initiative and every non-terminal
    /// package beneath it are frozen in one transaction. Already paused
    /// packages keep their original paused_from, while terminal packages are
    /// never rewritten. Repeating pause on a paused initiative is a no-op.
    pub fn pause_initiative(&mut self, initiative_id: i64) -> Result<Initiative, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        match initiative.status {
            InitiativeStatus::Paused => {
                tx.commit()?;
                return Ok(initiative);
            }
            InitiativeStatus::Active => {}
            _ => {
                return Err(HubError::InitiativeNotActive { initiative_id });
            }
        }

        let now = now_millis();
        tx.execute(
            "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![InitiativeStatus::Paused.as_str(), now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativePaused,
            Actor::Owner,
            None,
            json!({
                "from": InitiativeStatus::Active.as_str(),
                "to": InitiativeStatus::Paused.as_str(),
            }),
        )?);

        for package in load_work_packages_for_initiative(&tx, initiative_id)? {
            if matches!(
                package.status,
                WorkPackageStatus::Done | WorkPackageStatus::Cancelled | WorkPackageStatus::Paused
            ) {
                continue;
            }
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, paused_from = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![
                    WorkPackageStatus::Paused.as_str(),
                    package.status.as_str(),
                    now,
                    package.id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative_id,
                Some(package.id),
                TimelineEventType::WorkPackagePaused,
                Actor::Owner,
                None,
                json!({
                    "from": package.status.as_str(),
                    "to": WorkPackageStatus::Paused.as_str(),
                    "reason": "initiative_paused",
                }),
            )?);
        }
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Resume a single paused initiative. Every package frozen by this
    /// initiative stop is restored verbatim from paused_from; terminal
    /// packages and independently paused packages stay as they are. An IN_DEV
    /// restoration receives a fresh heartbeat so the emergency stop interval
    /// is never charged as a stall. Repeating resume on an active initiative
    /// is a no-op. A global emergency pause still wins.
    pub fn resume_initiative(&mut self, initiative_id: i64) -> Result<Initiative, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        match initiative.status {
            InitiativeStatus::Active => {
                tx.commit()?;
                return Ok(initiative);
            }
            InitiativeStatus::Paused => {}
            _ => {
                return Err(HubError::InitiativeNotActive { initiative_id });
            }
        }
        if is_globally_paused(&tx)? {
            return Err(HubError::GloballyPaused);
        }

        let now = now_millis();
        tx.execute(
            "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![InitiativeStatus::Active.as_str(), now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeResumed,
            Actor::Owner,
            None,
            json!({
                "from": InitiativeStatus::Paused.as_str(),
                "to": InitiativeStatus::Active.as_str(),
            }),
        )?);

        let mut restored_blocked_by_dep = false;
        for package in load_work_packages_for_initiative(&tx, initiative_id)? {
            if package.status != WorkPackageStatus::Paused
                || !was_paused_by_initiative(&tx, package.id)?
            {
                continue;
            }
            let paused_from = package.paused_from.ok_or_else(|| {
                HubError::CorruptData(format!(
                    "PAUSED work package {} has no paused_from",
                    package.id
                ))
            })?;
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, paused_from = NULL, updated_at = ?2
                 WHERE id = ?3",
                params![paused_from.as_str(), now, package.id],
            )?;
            if paused_from == WorkPackageStatus::InDev {
                tx.execute(
                    "UPDATE work_packages SET last_heartbeat_at = ?1 WHERE id = ?2",
                    params![now, package.id],
                )?;
            }
            restored_blocked_by_dep |= paused_from == WorkPackageStatus::BlockedByDep;
            events.push(record_event(
                &tx,
                initiative_id,
                Some(package.id),
                TimelineEventType::WorkPackageResumed,
                Actor::Owner,
                None,
                json!({
                    "from": WorkPackageStatus::Paused.as_str(),
                    "to": paused_from.as_str(),
                    "reason": "initiative_resumed",
                }),
            )?);
        }
        if restored_blocked_by_dep {
            unlock_eligible_dependents(&tx, initiative_id, Actor::System, &mut events)?;
        }
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Global emergency stop: every ACTIVE initiative becomes PAUSED and the
    /// persisted global gate blocks creation of new initiatives. Package rows
    /// are untouched, so a later resume restores their exact states. Returns
    /// only the initiatives changed by this call.
    pub fn pause_all(&mut self) -> Result<Vec<Initiative>, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_globally_paused(&tx, true)?;
        let ids: Vec<i64> = {
            let mut statement =
                tx.prepare("SELECT id FROM initiatives WHERE status = 'ACTIVE' ORDER BY id")?;
            let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut paused = Vec::with_capacity(ids.len());
        for initiative_id in ids {
            let now = now_millis();
            tx.execute(
                "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![InitiativeStatus::Paused.as_str(), now, initiative_id],
            )?;
            events.push(record_event(
                &tx,
                initiative_id,
                None,
                TimelineEventType::InitiativePaused,
                Actor::Owner,
                None,
                json!({
                    "from": InitiativeStatus::Active.as_str(),
                    "to": InitiativeStatus::Paused.as_str(),
                }),
            )?);
            paused.push(load_initiative(&tx, initiative_id)?);
        }
        tx.commit()?;
        self.dispatch(&events);
        Ok(paused)
    }

    /// Resume all globally paused initiatives and reopen the global gate.
    /// Package states are untouched; a package independently paused remains
    /// PAUSED until its own resume. IN_DEV heartbeats are refreshed so time
    /// spent frozen by the global pause is never counted as a stall.
    /// Returns only the initiatives changed by this call.
    pub fn resume_all(&mut self) -> Result<Vec<Initiative>, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_globally_paused(&tx, false)?;
        let ids: Vec<i64> = {
            let mut statement =
                tx.prepare("SELECT id FROM initiatives WHERE status = 'PAUSED' ORDER BY id")?;
            let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut resumed = Vec::with_capacity(ids.len());
        for initiative_id in ids {
            let now = now_millis();
            tx.execute(
                "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![InitiativeStatus::Active.as_str(), now, initiative_id],
            )?;
            tx.execute(
                "UPDATE work_packages
                 SET last_heartbeat_at = ?1
                 WHERE initiative_id = ?2 AND status = 'IN_DEV'",
                params![now, initiative_id],
            )?;
            events.push(record_event(
                &tx,
                initiative_id,
                None,
                TimelineEventType::InitiativeResumed,
                Actor::Owner,
                None,
                json!({
                    "from": InitiativeStatus::Paused.as_str(),
                    "to": InitiativeStatus::Active.as_str(),
                }),
            )?);
            resumed.push(load_initiative(&tx, initiative_id)?);
        }
        tx.commit()?;
        self.dispatch(&events);
        Ok(resumed)
    }
}
