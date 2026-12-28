use rusqlite::{TransactionBehavior, params};
use serde_json::Value;

use super::{
    Hub, active_session_id, ensure_initiative_active, load_initiative, load_work_package,
    now_millis, record_event, require_non_empty,
};
use crate::error::HubError;
use crate::model::*;

impl Hub {
    /// Persist the worktree and temporary branch allocated for a work package.
    /// Re-binding the same pair is idempotent; silently overwriting another
    /// binding is rejected so cleanup can never lose track of a worktree.
    pub fn bind_worktree(
        &mut self,
        work_package_id: i64,
        worktree_path: &str,
        branch_name: &str,
    ) -> Result<WorkPackage, HubError> {
        require_non_empty("worktree_path", worktree_path)?;
        require_non_empty("branch_name", branch_name)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        if matches!(
            package.status,
            WorkPackageStatus::Done | WorkPackageStatus::Cancelled
        ) {
            return Err(HubError::Validation(format!(
                "cannot bind a worktree to work package {} in state {}",
                package.code, package.status
            )));
        }
        if package.worktree_path.is_some() || package.branch_name.is_some() {
            if package.worktree_path.as_deref() == Some(worktree_path)
                && package.branch_name.as_deref() == Some(branch_name)
            {
                tx.commit()?;
                return Ok(package);
            }
            return Err(HubError::Validation(format!(
                "work package {work_package_id} is already bound to another worktree or branch"
            )));
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET worktree_path = ?1, branch_name = ?2, updated_at = ?3
             WHERE id = ?4",
            params![worktree_path, branch_name, now, work_package_id],
        )?;
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Clear the persisted worktree/branch binding. This data-layer operation
    /// deliberately works on terminal and paused packages so terminal cleanup
    /// can always clear stale bindings.
    pub fn clear_worktree(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        if package.worktree_path.is_none() && package.branch_name.is_none() {
            tx.commit()?;
            return Ok(package);
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET worktree_path = NULL, branch_name = NULL, updated_at = ?1
             WHERE id = ?2",
            params![now, work_package_id],
        )?;
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Evidence-aware sibling of [`Hub::submit_work_package`]. Keeps the
    /// WP-01 signature untouched while flattening structured gate evidence
    /// (`diff_stat`, `verify_output`, ...) into the `SubmissionReceived`
    /// payload at the moment the state enters `GATE_CHECKING`.
    pub fn submit_work_package_with_evidence(
        &mut self,
        work_package_id: i64,
        summary: &str,
        evidence: &Value,
    ) -> Result<WorkPackage, HubError> {
        let evidence_object = evidence
            .as_object()
            .ok_or_else(|| HubError::Validation("gate evidence must be a JSON object".into()))?;
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        if package.status != WorkPackageStatus::InDev {
            return Err(HubError::InvalidTransition {
                work_package_id,
                from: package.status,
                to: WorkPackageStatus::GateChecking,
            });
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                WorkPackageStatus::GateChecking.as_str(),
                now,
                work_package_id
            ],
        )?;
        let session_id = active_session_id(&tx, work_package_id, Seat::Lead)?;
        let mut payload = Value::Object(evidence_object.clone());
        if let Some(object) = payload.as_object_mut() {
            object.insert("summary".into(), Value::String(summary.trim().to_owned()));
            object.insert(
                "from".into(),
                Value::String(WorkPackageStatus::InDev.as_str().to_owned()),
            );
            object.insert(
                "to".into(),
                Value::String(WorkPackageStatus::GateChecking.as_str().to_owned()),
            );
        }
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::SubmissionReceived,
            Actor::Lead,
            session_id.as_deref(),
            payload,
        )?);
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }
}
