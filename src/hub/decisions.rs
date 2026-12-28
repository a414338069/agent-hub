use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

use super::{
    DECISION_COLUMNS, Hub, allocate_code, ensure_initiative_active, load_decision, load_initiative,
    load_work_package, map_decision_row, now_millis, record_event, require_non_empty,
};
use crate::error::HubError;
use crate::model::*;

fn anomaly_background(anomaly: AnomalyKind, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("执行异常（{}）：执行端未上报补充详情。", anomaly.as_str())
    } else {
        format!("执行异常（{}）：{detail}", anomaly.as_str())
    }
}

fn anomaly_options() -> Vec<String> {
    vec![
        "不重置重试计数，返回开发继续处理".to_owned(),
        "重置对应重试计数并继续开发".to_owned(),
        "取消工作包".to_owned(),
    ]
}

fn anomaly_advice() -> String {
    "请先核对执行证据；仅在确认问题可恢复时重置对应重试计数并继续，否则取消工作包。".to_owned()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn open_decision_tx(
    conn: &Connection,
    initiative_id: i64,
    work_package_id: i64,
    kind: DecisionKind,
    background: String,
    options: Vec<String>,
    architect_advice: String,
    recommended_action: Option<ResolutionActionKind>,
    actor: Actor,
    events: &mut Vec<TimelineEvent>,
) -> Result<Decision, HubError> {
    let open_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM decisions WHERE work_package_id = ?1 AND status = 'OPEN'",
        params![work_package_id],
        |row| row.get(0),
    )?;
    if open_count > 0 {
        return Err(HubError::OpenDecisionExists { work_package_id });
    }
    let code = allocate_code(conn, "decisions", "DEC")?;
    let options_json = serde_json::to_string(&options)
        .map_err(|error| HubError::Serialization(error.to_string()))?;
    let now = now_millis();
    conn.execute(
        "INSERT INTO decisions
            (code, work_package_id, kind, background, options, architect_advice, status, created_at,
             recommended_action)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            code,
            work_package_id,
            kind.as_str(),
            background,
            options_json,
            architect_advice,
            DecisionStatus::Open.as_str(),
            now,
            recommended_action.map(ResolutionActionKind::as_str)
        ],
    )?;
    let decision_id = conn.last_insert_rowid();
    let decision = load_decision(conn, decision_id)?;
    events.push(record_event(
        conn,
        initiative_id,
        Some(work_package_id),
        TimelineEventType::DecisionCreated,
        actor,
        None,
        json!({
            "decision_id": decision.id,
            "code": decision.code,
            "kind": decision.kind.as_str(),
            "status": decision.status.as_str(),
            "recommended_action": decision.recommended_action.map(ResolutionActionKind::as_str),
        }),
    )?);
    Ok(decision)
}

impl Hub {
    pub fn get_decision(&self, decision_id: i64) -> Result<Decision, HubError> {
        load_decision(&self.conn, decision_id)
    }

    pub fn list_decisions(
        &self,
        work_package_id: Option<i64>,
        status: Option<DecisionStatus>,
    ) -> Result<Vec<Decision>, HubError> {
        let mut sql = format!("SELECT {DECISION_COLUMNS} FROM decisions");
        let mut clauses: Vec<&str> = Vec::new();
        if work_package_id.is_some() {
            clauses.push("work_package_id = ?1");
        }
        if status.is_some() {
            clauses.push(if work_package_id.is_some() {
                "status = ?2"
            } else {
                "status = ?1"
            });
        }
        if clauses.is_empty() {
            // `id > 0` lets the planner use the INTEGER PRIMARY KEY range
            // instead of reporting a full-table SCAN for the unfiltered list.
            clauses.push("id > 0");
        }
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
        sql.push_str(" ORDER BY id");
        let mut statement = self.conn.prepare_cached(&sql)?;
        let map_row = |row: &rusqlite::Row<'_>| map_decision_row(row);
        let mut decisions = Vec::new();
        match (work_package_id, status) {
            (Some(package_id), Some(status)) => {
                let rows = statement.query_map(params![package_id, status.as_str()], map_row)?;
                for row in rows {
                    decisions.push(row?);
                }
            }
            (Some(package_id), None) => {
                let rows = statement.query_map(params![package_id], map_row)?;
                for row in rows {
                    decisions.push(row?);
                }
            }
            (None, Some(status)) => {
                let rows = statement.query_map(params![status.as_str()], map_row)?;
                for row in rows {
                    decisions.push(row?);
                }
            }
            (None, None) => {
                let rows = statement.query_map([], map_row)?;
                for row in rows {
                    decisions.push(row?);
                }
            }
        }
        Ok(decisions)
    }

    pub fn open_decision_for_work_package(
        &self,
        work_package_id: i64,
    ) -> Result<Option<Decision>, HubError> {
        load_work_package(&self.conn, work_package_id)?;
        let decision_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM decisions
                 WHERE work_package_id = ?1 AND status = 'OPEN'
                 ORDER BY id DESC LIMIT 1",
                params![work_package_id],
                |row| row.get(0),
            )
            .optional()?;
        match decision_id {
            Some(id) => load_decision(&self.conn, id).map(Some),
            None => Ok(None),
        }
    }

    /// A seat reports a blueprint gap/boundary and blocks the package until an
    /// owner resolution arrives.
    pub fn escalate_blueprint(
        &mut self,
        work_package_id: i64,
        seat: Seat,
        background: &str,
        options: Vec<String>,
        architect_advice: &str,
    ) -> Result<Decision, HubError> {
        require_non_empty("background", background)?;
        require_non_empty("architect_advice", architect_advice)?;
        if options.is_empty() || options.iter().any(|option| option.trim().is_empty()) {
            return Err(HubError::Validation(
                "options must contain at least one non-empty option".into(),
            ));
        }
        let options: Vec<String> = options
            .into_iter()
            .map(|option| option.trim().to_owned())
            .collect();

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
        if !matches!(
            package.status,
            WorkPackageStatus::ReadyForDev
                | WorkPackageStatus::InDev
                | WorkPackageStatus::GateChecking
                | WorkPackageStatus::InReview
                | WorkPackageStatus::Merging
        ) {
            return Err(HubError::RedlineNotApplicable {
                work_package_id,
                status: package.status,
                reason: "blueprint_boundary",
            });
        }
        let from = package.status;
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, blocked_from = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::BlockedOnHuman.as_str(),
                from.as_str(),
                now,
                work_package_id
            ],
        )?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(work_package_id),
            TimelineEventType::WorkPackageStateChanged,
            Actor::from(seat),
            None,
            json!({
                "from": from.as_str(),
                "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                "reason": "blueprint_boundary",
            }),
        )?);
        let decision = open_decision_tx(
            &tx,
            package.initiative_id,
            work_package_id,
            DecisionKind::BlueprintBoundary,
            background.to_owned(),
            options,
            architect_advice.to_owned(),
            None,
            Actor::from(seat),
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(decision)
    }

    /// Report an execution-end error (`error`), pending input (`blocked`) or a
    /// timeout. All three are the fourth redline and use one decision kind.
    pub fn report_execution_anomaly(
        &mut self,
        work_package_id: i64,
        anomaly: AnomalyKind,
        detail: &str,
    ) -> Result<Decision, HubError> {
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
            return Err(HubError::RedlineNotApplicable {
                work_package_id,
                status: package.status,
                reason: "execution_anomaly",
            });
        }
        let now = now_millis();
        if anomaly == AnomalyKind::Error {
            // The active lead turn has died. Release the per-seat ACTIVE slot
            // in the same transaction so reconciliation can register a new
            // lead session after the owner resolves the anomaly.
            let _ = Hub::fail_active_lead_session_tx(&tx, work_package_id, now)?;
        }
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, blocked_from = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::BlockedOnHuman.as_str(),
                WorkPackageStatus::InDev.as_str(),
                now,
                work_package_id
            ],
        )?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(work_package_id),
            TimelineEventType::WorkPackageStateChanged,
            Actor::System,
            None,
            json!({
                "from": WorkPackageStatus::InDev.as_str(),
                "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                "reason": "execution_anomaly",
                "anomaly": anomaly.as_str(),
                "detail": detail.trim(),
            }),
        )?);
        let decision = open_decision_tx(
            &tx,
            package.initiative_id,
            work_package_id,
            DecisionKind::ExecutionAnomaly,
            anomaly_background(anomaly, detail),
            anomaly_options(),
            anomaly_advice(),
            Some(ResolutionActionKind::ResetRetriesAndContinue),
            Actor::System,
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(decision)
    }

    /// Mark a package high-risk and require explicit owner release.
    pub fn mark_high_risk(
        &mut self,
        work_package_id: i64,
        reason: &str,
    ) -> Result<Decision, HubError> {
        require_non_empty("reason", reason)?;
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
        if !matches!(
            package.status,
            WorkPackageStatus::ReadyForDev
                | WorkPackageStatus::InDev
                | WorkPackageStatus::GateChecking
                | WorkPackageStatus::InReview
                | WorkPackageStatus::Merging
        ) {
            return Err(HubError::RedlineNotApplicable {
                work_package_id,
                status: package.status,
                reason: "high_risk",
            });
        }
        let from = package.status;
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET is_high_risk = 1, high_risk_released = 0, status = ?1,
                 blocked_from = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::BlockedOnHuman.as_str(),
                from.as_str(),
                now,
                work_package_id
            ],
        )?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(work_package_id),
            TimelineEventType::WorkPackageStateChanged,
            Actor::Architect,
            None,
            json!({
                "from": from.as_str(),
                "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                "reason": "high_risk_marked",
                "detail": reason.trim(),
            }),
        )?);
        let decision = open_decision_tx(
            &tx,
            package.initiative_id,
            work_package_id,
            DecisionKind::HighRisk,
            format!("High-risk change marked before acceptance/merge: {}", reason.trim()),
            vec![
                "Approve high-risk change".to_owned(),
                "Cancel work package".to_owned(),
            ],
            "Verify test evidence and the change boundary, then explicitly release the risk or cancel the work package."
                .to_owned(),
            None,
            Actor::Architect,
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(decision)
    }

    /// Run one watchdog sweep over every IN_DEV package in ACTIVE
    /// initiatives. Each package goes through the same audited
    /// [`Hub::detect_stall`] path, so thresholds, pause semantics, decision
    /// creation and event dispatch stay in one place.
    pub fn detect_stalled_work_packages(&mut self, now_ms: i64) -> Result<Vec<Decision>, HubError> {
        let ids: Vec<i64> = {
            let mut statement = self.conn.prepare(
                "SELECT wp.id
                 FROM work_packages wp
                 JOIN initiatives i ON i.id = wp.initiative_id
                 WHERE wp.status = 'IN_DEV' AND i.status = 'ACTIVE'
                 ORDER BY wp.id",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row?);
            }
            ids
        };
        let mut decisions = Vec::new();
        for work_package_id in ids {
            if let Some(decision) = self.detect_stall(work_package_id, now_ms)? {
                decisions.push(decision);
            }
        }
        Ok(decisions)
    }

    /// Watchdog seam: escalate an IN_DEV package once its last heartbeat is
    /// older than `stall_timeout_minutes`. The caller injects `now_ms` so tests
    /// and future workers are deterministic. Paused/global-paused packages are
    /// never timed out.
    pub fn detect_stall(
        &mut self,
        work_package_id: i64,
        now_ms: i64,
    ) -> Result<Option<Decision>, HubError> {
        let timeout_ms = i64::try_from(self.config.stall_timeout_minutes)
            .ok()
            .and_then(|minutes| minutes.checked_mul(60_000))
            .ok_or_else(|| HubError::Validation("stall_timeout_minutes is too large".into()))?;
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        if initiative.status != InitiativeStatus::Active
            || package.status != WorkPackageStatus::InDev
        {
            return Ok(None);
        }
        let last_heartbeat = package
            .last_heartbeat_at
            .ok_or(HubError::MissingHeartbeat { work_package_id })?;
        let elapsed = now_ms.saturating_sub(last_heartbeat);
        if elapsed <= timeout_ms {
            return Ok(None);
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, blocked_from = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::BlockedOnHuman.as_str(),
                WorkPackageStatus::InDev.as_str(),
                now,
                work_package_id
            ],
        )?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(work_package_id),
            TimelineEventType::WorkPackageStateChanged,
            Actor::System,
            None,
            json!({
                "from": WorkPackageStatus::InDev.as_str(),
                "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                "reason": "execution_anomaly",
                "anomaly": AnomalyKind::Timeout.as_str(),
                "elapsed_ms": elapsed,
                "stall_timeout_minutes": self.config.stall_timeout_minutes,
            }),
        )?);
        let background = format!(
            "执行异常（timeout）：已连续 {elapsed} 毫秒无心跳进展；失联超时为 {} 分钟。",
            self.config.stall_timeout_minutes
        );
        let decision = open_decision_tx(
            &tx,
            package.initiative_id,
            work_package_id,
            DecisionKind::ExecutionAnomaly,
            background,
            anomaly_options(),
            anomaly_advice(),
            Some(ResolutionActionKind::ResetRetriesAndContinue),
            Actor::System,
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(Some(decision))
    }

    /// Owner-only resolution entry. It is the only path that can update a
    /// locked blueprint, approve high risk, reset retry counters or cancel a
    /// blocked work package.
    pub fn resolve_decision(
        &mut self,
        decision_id: i64,
        action: ResolutionAction,
        comment: Option<&str>,
    ) -> Result<Decision, HubError> {
        let action_kind = action.kind();
        let comment = comment.map(str::trim).filter(|text| !text.is_empty());
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let decision = load_decision(&tx, decision_id)?;
        if decision.status != DecisionStatus::Open {
            return Err(HubError::DecisionAlreadyResolved { decision_id });
        }
        let package = load_work_package(&tx, decision.work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status != WorkPackageStatus::BlockedOnHuman {
            return Err(HubError::WorkPackageNotBlocked {
                work_package_id: package.id,
                status: package.status,
            });
        }
        let blocked_from = package.blocked_from.ok_or_else(|| {
            HubError::CorruptData(format!(
                "BLOCKED_ON_HUMAN work package {} has no blocked_from",
                package.id
            ))
        })?;
        let allowed: &[ResolutionActionKind] = match decision.kind {
            DecisionKind::ReworkBreaker
            | DecisionKind::MergeConflict
            | DecisionKind::ExecutionAnomaly => &[
                ResolutionActionKind::AcceptAdvice,
                ResolutionActionKind::Directive,
                ResolutionActionKind::ResetRetriesAndContinue,
                ResolutionActionKind::CancelWorkPackage,
            ],
            DecisionKind::BlueprintBoundary => &[
                ResolutionActionKind::AcceptAdvice,
                ResolutionActionKind::Directive,
                ResolutionActionKind::UpdateBlueprint,
                ResolutionActionKind::CancelWorkPackage,
            ],
            DecisionKind::HighRisk => &[
                ResolutionActionKind::ApproveHighRisk,
                ResolutionActionKind::CancelWorkPackage,
            ],
        };
        if !allowed.contains(&action_kind) {
            return Err(HubError::ResolutionNotAllowed {
                kind: decision.kind,
                action: action_kind,
            });
        }
        if action_kind == ResolutionActionKind::Directive && comment.is_none() {
            return Err(HubError::CommentRequired {
                action: action_kind,
            });
        }

        let now = now_millis();
        let mut blueprint_version: Option<u32> = None;
        let mut reset_counters: Vec<&'static str> = Vec::new();
        let (new_status, refresh_heartbeat) = match action {
            ResolutionAction::AcceptAdvice | ResolutionAction::Directive => {
                // A breaker raised by the mechanical gate was blocked from
                // GATE_CHECKING. Returning there would leave the package with no
                // legal transition (submit/heartbeat both require IN_DEV), so
                // an accepted advice or directive must resume development.
                let target = if blocked_from == WorkPackageStatus::GateChecking {
                    WorkPackageStatus::InDev
                } else {
                    blocked_from
                };
                (target, target == WorkPackageStatus::InDev)
            }
            ResolutionAction::ResetRetriesAndContinue => {
                // Reset only the retry budget that triggered this redline.
                // Unrelated history counters stay intact so repeated reviews or
                // gate runs keep their audit value.
                let reset_gate = blocked_from == WorkPackageStatus::GateChecking;
                let reset_conflict = decision.kind == DecisionKind::MergeConflict
                    || blocked_from == WorkPackageStatus::Merging;
                let reset_review = !reset_gate
                    && !reset_conflict
                    && matches!(
                        blocked_from,
                        WorkPackageStatus::InReview | WorkPackageStatus::InDev
                    );
                if reset_gate {
                    tx.execute(
                        "UPDATE work_packages SET gate_failures = 0 WHERE id = ?1",
                        params![package.id],
                    )?;
                    reset_counters.push("gate_failures");
                }
                if reset_review {
                    tx.execute(
                        "UPDATE work_packages SET review_round = 0 WHERE id = ?1",
                        params![package.id],
                    )?;
                    reset_counters.push("review_round");
                }
                if reset_conflict {
                    tx.execute(
                        "UPDATE work_packages SET conflict_retries = 0 WHERE id = ?1",
                        params![package.id],
                    )?;
                    reset_counters.push("conflict_retries");
                }
                (WorkPackageStatus::InDev, true)
            }
            ResolutionAction::UpdateBlueprint { blueprint_markdown } => {
                require_non_empty("blueprint_markdown", &blueprint_markdown)?;
                let version = initiative
                    .blueprint_version
                    .checked_add(1)
                    .ok_or_else(|| HubError::Validation("blueprint_version overflow".into()))?;
                tx.execute(
                    "UPDATE initiatives
                     SET blueprint_markdown = ?1, blueprint_version = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![blueprint_markdown, i64::from(version), now, initiative.id],
                )?;
                blueprint_version = Some(version);
                (blocked_from, blocked_from == WorkPackageStatus::InDev)
            }
            ResolutionAction::ApproveHighRisk => {
                tx.execute(
                    "UPDATE work_packages SET high_risk_released = 1 WHERE id = ?1",
                    params![package.id],
                )?;
                (blocked_from, blocked_from == WorkPackageStatus::InDev)
            }
            ResolutionAction::CancelWorkPackage => (WorkPackageStatus::Cancelled, false),
        };

        if let Some(version) = blueprint_version {
            events.push(record_event(
                &tx,
                initiative.id,
                None,
                TimelineEventType::BlueprintUpdated,
                Actor::Owner,
                None,
                json!({
                    "version": version,
                    "via_decision": decision.code,
                }),
            )?);
        }
        if new_status == WorkPackageStatus::Cancelled {
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, blocked_from = NULL, paused_from = NULL, updated_at = ?2
                 WHERE id = ?3",
                params![new_status.as_str(), now, package.id],
            )?;
        } else {
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, blocked_from = NULL, updated_at = ?2
                 WHERE id = ?3",
                params![new_status.as_str(), now, package.id],
            )?;
            if refresh_heartbeat {
                tx.execute(
                    "UPDATE work_packages SET last_heartbeat_at = ?1 WHERE id = ?2",
                    params![now, package.id],
                )?;
            }
        }
        tx.execute(
            "UPDATE decisions
             SET status = 'RESOLVED', resolution_action = ?1,
                 resolution_comment = ?2, resolved_at = ?3
             WHERE id = ?4",
            params![action_kind.as_str(), comment, now, decision.id],
        )?;
        let mut resolved_payload = json!({
            "decision_id": decision.id,
            "code": decision.code,
            "action": action_kind.as_str(),
            "comment": comment,
            "status": new_status.as_str(),
        });
        if action_kind == ResolutionActionKind::ResetRetriesAndContinue {
            resolved_payload["reset_counters"] = json!(reset_counters);
        }
        events.push(record_event(
            &tx,
            initiative.id,
            Some(package.id),
            TimelineEventType::DecisionResolved,
            Actor::Owner,
            None,
            resolved_payload,
        )?);
        let resolved = load_decision(&tx, decision.id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(resolved)
    }
}
