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
    let detail = if detail.is_empty() {
        "执行端未上报补充详情。"
    } else {
        detail
    };
    format!("执行异常（{}）：{detail}", anomaly.as_str())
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

/// Creation-time routing metadata for a decision.
#[derive(Debug, Clone, Copy)]
pub(super) struct NewDecisionMeta {
    pub trigger_source: DecisionTriggerSource,
    pub owner_tier: OwnerTier,
    pub escalated_from_tier: Option<OwnerTier>,
}

/// Apply the two-tier routing matrix at decision creation time.
///
/// Technical/environment failures (`gate_failure`, `merge_conflict`,
/// `execution_anomaly_error`, `execution_anomaly_timeout`) go to the architect
/// while the work package still has intervention budget; reaching the budget
/// sends them straight to the owner with `escalated_from_tier = ARCHITECT`.
/// Review rejections, blocked DSH prompts, blueprint boundaries and high risk
/// always reach the owner.
pub(super) fn routed_meta(
    trigger_source: DecisionTriggerSource,
    interventions: u32,
    max_interventions: u32,
) -> NewDecisionMeta {
    if trigger_source.is_architect_routable() && interventions < max_interventions {
        NewDecisionMeta {
            trigger_source,
            owner_tier: OwnerTier::Architect,
            escalated_from_tier: None,
        }
    } else if trigger_source.is_architect_routable() {
        NewDecisionMeta {
            trigger_source,
            owner_tier: OwnerTier::Human,
            escalated_from_tier: Some(OwnerTier::Architect),
        }
    } else {
        NewDecisionMeta {
            trigger_source,
            owner_tier: OwnerTier::Human,
            escalated_from_tier: None,
        }
    }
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
    meta: NewDecisionMeta,
    raw_evidence: Option<String>,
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
    let escalated_at = if meta.owner_tier == OwnerTier::Human && meta.escalated_from_tier.is_some() {
        Some(now)
    } else {
        None
    };
    conn.execute(
        "INSERT INTO decisions
            (code, work_package_id, kind, background, options, architect_advice, status, created_at,
             recommended_action, owner_tier, trigger_source, escalated_from_tier, escalated_at,
             raw_evidence)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            code,
            work_package_id,
            kind.as_str(),
            background,
            options_json,
            architect_advice,
            DecisionStatus::Open.as_str(),
            now,
            recommended_action.map(ResolutionActionKind::as_str),
            meta.owner_tier.as_str(),
            meta.trigger_source.as_str(),
            meta.escalated_from_tier.map(OwnerTier::as_str),
            escalated_at,
            raw_evidence,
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
            "owner_tier": decision.owner_tier.as_str(),
            "trigger_source": decision.trigger_source.map(DecisionTriggerSource::as_str),
            "escalated_from_tier": decision.escalated_from_tier.map(OwnerTier::as_str),
        }),
    )?);
    Ok(decision)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolutionRole {
    Owner,
    Architect,
}

fn trimmed_non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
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
        self.list_decisions_filtered(work_package_id, status, None)
    }

    /// List decisions with an optional owner-tier filter. The SQL is built
    /// dynamically so filtered queries keep using the aligned indexes.
    pub fn list_decisions_filtered(
        &self,
        work_package_id: Option<i64>,
        status: Option<DecisionStatus>,
        owner_tier: Option<OwnerTier>,
    ) -> Result<Vec<Decision>, HubError> {
        let mut sql = format!("SELECT {DECISION_COLUMNS} FROM decisions");
        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(package_id) = work_package_id {
            values.push(package_id.into());
            clauses.push(format!("work_package_id = ?{}", values.len()));
        }
        if let Some(status) = status {
            values.push(status.as_str().to_owned().into());
            clauses.push(format!("status = ?{}", values.len()));
        }
        if let Some(tier) = owner_tier {
            values.push(tier.as_str().to_owned().into());
            clauses.push(format!("owner_tier = ?{}", values.len()));
        }
        if clauses.is_empty() {
            // `id > 0` lets the planner use the INTEGER PRIMARY KEY range
            // instead of reporting a full-table SCAN for the unfiltered list.
            clauses.push("id > 0".to_owned());
        }
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
        sql.push_str(" ORDER BY id");
        let mut statement = self.conn.prepare_cached(&sql)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(values), map_decision_row)?;
        let mut decisions = Vec::new();
        for row in rows {
            decisions.push(row?);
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
    /// owner resolution arrives. Blueprint boundaries always go to the owner.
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
            routed_meta(
                DecisionTriggerSource::BlueprintBoundary,
                package.architect_interventions,
                self.config.max_architect_interventions,
            ),
            Some(background.trim().to_owned()),
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(decision)
    }

    /// Report an execution-end error (`error`), pending input (`blocked`) or a
    /// timeout. All three are the fourth redline and use one decision kind.
    /// Error/timeout are technical faults the architect may handle within its
    /// budget; a DSH prompt blocked on the owner always goes straight to human.
    pub fn report_execution_anomaly(
        &mut self,
        work_package_id: i64,
        anomaly: AnomalyKind,
        detail: &str,
    ) -> Result<Decision, HubError> {
        let trigger = match anomaly {
            AnomalyKind::Error => DecisionTriggerSource::ExecutionAnomalyError,
            AnomalyKind::Blocked => DecisionTriggerSource::ExecutionAnomalyBlocked,
            AnomalyKind::Timeout => DecisionTriggerSource::ExecutionAnomalyTimeout,
        };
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
            // lead session after the decision is resolved.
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
        let background = anomaly_background(anomaly, detail);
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
            routed_meta(
                trigger,
                package.architect_interventions,
                self.config.max_architect_interventions,
            ),
            Some(detail.trim().to_owned()).filter(|text| !text.is_empty()),
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(decision)
    }

    /// Mark a package high-risk and require explicit owner release. High risk
    /// always bypasses the architect tier.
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
            routed_meta(
                DecisionTriggerSource::HighRisk,
                package.architect_interventions,
                self.config.max_architect_interventions,
            ),
            Some(reason.trim().to_owned()),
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
    /// never timed out. A stall is an execution timeout and follows the
    /// technical routing rules.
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
            routed_meta(
                DecisionTriggerSource::ExecutionAnomalyTimeout,
                package.architect_interventions,
                self.config.max_architect_interventions,
            ),
            Some(format!(
                "elapsed_ms={elapsed}; stall_timeout_minutes={}",
                self.config.stall_timeout_minutes
            )),
            &mut events,
        )?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(Some(decision))
    }

    /// Owner-only resolution entry. It can resolve decisions of either tier,
    /// update a locked blueprint, approve high risk, reset retry counters or
    /// cancel a blocked work package.
    pub fn resolve_decision(
        &mut self,
        decision_id: i64,
        action: ResolutionAction,
        comment: Option<&str>,
    ) -> Result<Decision, HubError> {
        self.resolve_decision_with_role(decision_id, action, comment, ResolutionRole::Owner)
    }

    /// Architect-seat resolution entry restricted to ARCHITECT-tier open
    /// decisions, a strict action whitelist, a mandatory comment and the
    /// per-package intervention budget checked/incremented atomically.
    pub fn architect_resolve_decision(
        &mut self,
        decision_id: i64,
        action: ResolutionAction,
        comment: Option<&str>,
    ) -> Result<Decision, HubError> {
        self.resolve_decision_with_role(decision_id, action, comment, ResolutionRole::Architect)
    }

    fn resolve_decision_with_role(
        &mut self,
        decision_id: i64,
        action: ResolutionAction,
        comment: Option<&str>,
        role: ResolutionRole,
    ) -> Result<Decision, HubError> {
        let action_kind = action.kind();
        let comment = comment.map(str::trim).filter(|text| !text.is_empty());
        if role == ResolutionRole::Architect && comment.is_none() {
            return Err(HubError::CommentRequired {
                action: action_kind,
            });
        }
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let decision = load_decision(&tx, decision_id)?;
        if decision.status != DecisionStatus::Open {
            return Err(HubError::DecisionAlreadyResolved { decision_id });
        }
        match role {
            ResolutionRole::Owner => {}
            ResolutionRole::Architect => {
                if decision.owner_tier != OwnerTier::Architect {
                    return Err(HubError::Forbidden(format!(
                        "decision {} is owned by {}; only ARCHITECT-tier decisions can be resolved by the architect",
                        decision.code,
                        decision.owner_tier.as_str()
                    )));
                }
                if matches!(
                    decision.trigger_source,
                    Some(DecisionTriggerSource::ReviewRejection)
                        | Some(DecisionTriggerSource::ExecutionAnomalyBlocked)
                ) {
                    return Err(HubError::Forbidden(format!(
                        "decision {} was raised from a human-only trigger; it cannot be resolved by the architect",
                        decision.code
                    )));
                }
                let allowed: &[ResolutionActionKind] = match decision.kind {
                    DecisionKind::ReworkBreaker | DecisionKind::MergeConflict => {
                        &[ResolutionActionKind::ResetRetriesAndContinue]
                    }
                    DecisionKind::ExecutionAnomaly => &[
                        ResolutionActionKind::Directive,
                        ResolutionActionKind::ResetRetriesAndContinue,
                    ],
                    DecisionKind::BlueprintBoundary | DecisionKind::HighRisk => &[],
                };
                if !allowed.contains(&action_kind) {
                    return Err(HubError::Forbidden(format!(
                        "action {} is not allowed for an architect resolving {}",
                        action_kind.as_str(),
                        decision.kind.as_str()
                    )));
                }
            }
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
        if role == ResolutionRole::Owner {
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
        }

        let now = now_millis();
        let mut blueprint_version: Option<u32> = None;
        let mut reset_counters: Vec<&'static str> = Vec::new();
        let mut architect_interventions_reset = false;
        if role == ResolutionRole::Architect {
            // The budget check and increment happen inside this IMMEDIATE
            // transaction, so two concurrent architect resolves can never
            // exceed `max_architect_interventions`.
            if package.architect_interventions >= self.config.max_architect_interventions {
                return Err(HubError::Forbidden(format!(
                    "architect intervention limit reached for work package {}: {}/{}",
                    package.code,
                    package.architect_interventions,
                    self.config.max_architect_interventions
                )));
            }
            tx.execute(
                "UPDATE work_packages
                    SET architect_interventions = architect_interventions + 1, updated_at = ?1
                  WHERE id = ?2",
                params![now, package.id],
            )?;
        }
        let (new_status, refresh_heartbeat) = match action {
            ResolutionAction::AcceptAdvice | ResolutionAction::Directive => {
                // A breaker raised by the mechanical gate was blocked from
                // GATE_CHECKING and a merge conflict from MERGING. Returning
                // there would leave the package with no legal transition, so
                // an accepted advice or directive resumes development.
                let target = if blocked_from == WorkPackageStatus::GateChecking
                    || decision.kind == DecisionKind::MergeConflict
                {
                    WorkPackageStatus::InDev
                } else {
                    blocked_from
                };
                (target, target == WorkPackageStatus::InDev)
            }
            ResolutionAction::ResetRetriesAndContinue => {
                // Reset only the retry budget that triggered this redline.
                // Unrelated history counters stay intact so repeated reviews or
                // gate runs keep their audit value. Execution anomalies are a
                // pure availability failure: they refresh the heartbeat and
                // leave every counter (including review_round) untouched.
                let reset_gate = decision.kind == DecisionKind::ReworkBreaker
                    && blocked_from == WorkPackageStatus::GateChecking;
                let reset_review = decision.kind == DecisionKind::ReworkBreaker
                    && blocked_from == WorkPackageStatus::InReview;
                let reset_conflict = decision.kind == DecisionKind::MergeConflict
                    || blocked_from == WorkPackageStatus::Merging;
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
                if role == ResolutionRole::Owner {
                    architect_interventions_reset = true;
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
                architect_interventions_reset = true;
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
        if architect_interventions_reset {
            tx.execute(
                "UPDATE work_packages SET architect_interventions = 0 WHERE id = ?1",
                params![package.id],
            )?;
            if action_kind == ResolutionActionKind::ResetRetriesAndContinue {
                reset_counters.push("architect_interventions");
            }
        }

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
        let resolved_by = match role {
            ResolutionRole::Owner => Actor::Owner,
            ResolutionRole::Architect => Actor::Architect,
        };
        tx.execute(
            "UPDATE decisions
             SET status = 'RESOLVED', resolution_action = ?1,
                 resolution_comment = ?2, resolved_at = ?3, resolved_by = ?4
             WHERE id = ?5",
            params![
                action_kind.as_str(),
                comment,
                now,
                resolved_by.as_str(),
                decision.id
            ],
        )?;
        let mut resolved_payload = json!({
            "decision_id": decision.id,
            "code": decision.code,
            "action": action_kind.as_str(),
            "comment": comment,
            "status": new_status.as_str(),
            "owner_tier": decision.owner_tier.as_str(),
            "resolved_by": resolved_by.as_str(),
        });
        if action_kind == ResolutionActionKind::ResetRetriesAndContinue {
            resolved_payload["reset_counters"] = json!(reset_counters);
        }
        events.push(record_event(
            &tx,
            initiative.id,
            Some(package.id),
            TimelineEventType::DecisionResolved,
            resolved_by,
            None,
            resolved_payload,
        )?);
        let resolved = load_decision(&tx, decision.id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(resolved)
    }

    /// In-place escalation of an open ARCHITECT-tier decision to the owner.
    /// The package stays blocked, the decision keeps its id and options are
    /// updated when supplied; a `decision_escalated_to_human` event is emitted.
    pub fn escalate_decision_to_human(
        &mut self,
        decision_id: i64,
        input: HumanEscalationInput,
    ) -> Result<Decision, HubError> {
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let decision = load_decision(&tx, decision_id)?;
        if decision.status != DecisionStatus::Open {
            return Err(HubError::DecisionAlreadyResolved { decision_id });
        }
        if decision.owner_tier != OwnerTier::Architect {
            return Err(HubError::Forbidden(format!(
                "decision {} is owned by {}; only ARCHITECT-tier decisions can be escalated by the architect",
                decision.code,
                decision.owner_tier.as_str()
            )));
        }
        let package = load_work_package(&tx, decision.work_package_id)?;

        let options = match input.options {
            Some(options) if !options.is_empty() => {
                if options.iter().any(|option| option.trim().is_empty()) {
                    return Err(HubError::Validation(
                        "options must contain at least one non-empty option".into(),
                    ));
                }
                options
                    .into_iter()
                    .map(|option| option.trim().to_owned())
                    .collect()
            }
            _ => decision.options.clone(),
        };
        let architect_advice = input
            .architect_advice
            .as_deref()
            .and_then(trimmed_non_empty)
            .unwrap_or_else(|| decision.architect_advice.clone());
        let summary = input
            .summary
            .as_deref()
            .and_then(trimmed_non_empty)
            .or_else(|| input.comment.as_deref().and_then(trimmed_non_empty))
            .unwrap_or_else(|| decision.background.clone());
        let impact = input
            .impact
            .as_deref()
            .and_then(trimmed_non_empty)
            .unwrap_or_else(|| {
                format!(
                    "工作包 {} 保持阻塞，等待主人裁决后才能继续推进。",
                    package.code
                )
            });
        let why_human = input
            .why_human
            .as_deref()
            .and_then(trimmed_non_empty)
            .or_else(|| trimmed_non_empty(&architect_advice))
            .unwrap_or_else(|| "需要主人拍板后才能继续。".to_owned());
        let mut brief = json!({
            "summary": summary,
            "impact": impact,
            "why_human": why_human,
        });
        if let Some(effects) = input.option_effects.filter(|value| !value.is_null()) {
            brief["option_effects"] = effects;
        }
        let brief_json = serde_json::to_string(&brief)
            .map_err(|error| HubError::Serialization(error.to_string()))?;
        let options_json = serde_json::to_string(&options)
            .map_err(|error| HubError::Serialization(error.to_string()))?;
        let now = now_millis();
        tx.execute(
            "UPDATE decisions
                SET owner_tier = 'HUMAN',
                    escalated_from_tier = 'ARCHITECT',
                    escalated_at = ?1,
                    human_brief = ?2,
                    options = ?3,
                    architect_advice = ?4
              WHERE id = ?5",
            params![now, brief_json, options_json, architect_advice, decision.id],
        )?;
        let escalated = load_decision(&tx, decision.id)?;
        events.push(record_event(
            &tx,
            package.initiative_id,
            Some(package.id),
            TimelineEventType::DecisionEscalatedToHuman,
            Actor::Architect,
            None,
            json!({
                "decision_id": escalated.id,
                "code": escalated.code,
                "kind": escalated.kind.as_str(),
                "status": escalated.status.as_str(),
                "work_package_id": package.id,
                "work_package_code": package.code,
                "owner_tier": escalated.owner_tier.as_str(),
                "escalated_from_tier": escalated.escalated_from_tier.map(OwnerTier::as_str),
                "escalated_at": escalated.escalated_at,
                "human_brief": brief,
                "options": escalated.options,
                "architect_advice": escalated.architect_advice,
            }),
        )?);
        tx.commit()?;
        self.dispatch(&events);
        Ok(escalated)
    }
}
