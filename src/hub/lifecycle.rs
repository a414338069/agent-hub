use rusqlite::{TransactionBehavior, params};
use serde_json::json;

use super::{
    Hub, ensure_initiative_active, load_initiative, load_work_packages_for_initiative, now_millis,
    record_event,
};
use crate::error::HubError;
use crate::model::*;

impl Hub {
    /// Close an initiative only after every work package reached a terminal
    /// DONE/CANCELLED state and no decision remains OPEN. This is a data-layer
    /// transition; Git residue cleanup is performed by the workspace engine.
    pub fn complete_initiative(&mut self, initiative_id: i64) -> Result<Initiative, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let initiative = load_initiative(&tx, initiative_id)?;
        ensure_initiative_active(&initiative)?;
        let packages = load_work_packages_for_initiative(&tx, initiative_id)?;
        if let Some(package) = packages.iter().find(|package| {
            !matches!(
                package.status,
                WorkPackageStatus::Done | WorkPackageStatus::Cancelled
            )
        }) {
            return Err(HubError::Validation(format!(
                "initiative {} cannot be completed: work package {} is {}",
                initiative.code, package.code, package.status
            )));
        }
        let open_decisions: i64 = tx.query_row(
            "SELECT COUNT(*) FROM decisions
             WHERE status = 'OPEN'
               AND work_package_id IN (
                   SELECT id FROM work_packages WHERE initiative_id = ?1
               )",
            params![initiative_id],
            |row| row.get(0),
        )?;
        if open_decisions > 0 {
            return Err(HubError::Validation(format!(
                "initiative {} cannot be completed while {open_decisions} decision(s) are OPEN",
                initiative.code
            )));
        }
        let now = now_millis();
        tx.execute(
            "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![InitiativeStatus::Completed.as_str(), now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeCompleted,
            Actor::Owner,
            None,
            json!({
                "code": initiative.code,
                "from": initiative.status.as_str(),
                "to": InitiativeStatus::Completed.as_str(),
            }),
        )?);
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Owner cancellation is allowed from ACTIVE or PAUSED. Every non-terminal
    /// work package (active, paused, blocked, draft, dependency-blocked) becomes
    /// CANCELLED, and any still-OPEN decision is closed with
    /// `CANCEL_WORK_PACKAGE`. Git resources and bindings are intentionally left
    /// for `cleanup_initiative` so a failed filesystem cleanup can be retried.
    pub fn cancel_initiative(&mut self, initiative_id: i64) -> Result<Initiative, HubError> {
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
                "initiative {} cannot be cancelled from state {}",
                initiative.code, initiative.status
            )));
        }
        let packages = load_work_packages_for_initiative(&tx, initiative_id)?;
        let now = now_millis();
        for package in packages {
            if matches!(
                package.status,
                WorkPackageStatus::Done | WorkPackageStatus::Cancelled
            ) {
                continue;
            }
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, paused_from = NULL, blocked_from = NULL, updated_at = ?2
                 WHERE id = ?3",
                params![WorkPackageStatus::Cancelled.as_str(), now, package.id],
            )?;
            events.push(record_event(
                &tx,
                initiative_id,
                Some(package.id),
                TimelineEventType::WorkPackageStateChanged,
                Actor::Owner,
                None,
                json!({
                    "from": package.status.as_str(),
                    "to": WorkPackageStatus::Cancelled.as_str(),
                    "reason": "initiative_cancelled",
                }),
            )?);
            let open_decisions: Vec<(i64, String)> = {
                let mut statement = tx.prepare(
                    "SELECT id, code FROM decisions
                     WHERE work_package_id = ?1 AND status = 'OPEN'
                     ORDER BY id",
                )?;
                let rows = statement.query_map(params![package.id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut decisions = Vec::new();
                for row in rows {
                    decisions.push(row?);
                }
                decisions
            };
            for (decision_id, decision_code) in open_decisions {
                tx.execute(
                    "UPDATE decisions
                     SET status = 'RESOLVED', resolution_action = ?1,
                         resolution_comment = ?2, resolved_at = ?3
                     WHERE id = ?4 AND status = 'OPEN'",
                    params![
                        ResolutionActionKind::CancelWorkPackage.as_str(),
                        "Initiative cancelled by owner",
                        now,
                        decision_id
                    ],
                )?;
                events.push(record_event(
                    &tx,
                    initiative_id,
                    Some(package.id),
                    TimelineEventType::DecisionResolved,
                    Actor::Owner,
                    None,
                    json!({
                        "decision_id": decision_id,
                        "code": decision_code,
                        "action": ResolutionActionKind::CancelWorkPackage.as_str(),
                        "status": WorkPackageStatus::Cancelled.as_str(),
                        "reason": "initiative_cancelled",
                    }),
                )?);
            }
        }
        tx.execute(
            "UPDATE initiatives SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![InitiativeStatus::Cancelled.as_str(), now, initiative_id],
        )?;
        events.push(record_event(
            &tx,
            initiative_id,
            None,
            TimelineEventType::InitiativeCancelled,
            Actor::Owner,
            None,
            json!({
                "code": initiative.code,
                "from": initiative.status.as_str(),
                "to": InitiativeStatus::Cancelled.as_str(),
            }),
        )?);
        let updated = load_initiative(&tx, initiative_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }
}
