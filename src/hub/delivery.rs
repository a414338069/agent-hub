use rusqlite::{TransactionBehavior, params};
use serde_json::json;

use super::decisions::{open_decision_tx, routed_meta};
use super::wbs::unlock_eligible_dependents;
use super::{
    Hub, active_session_id, count_delivery_slots, ensure_initiative_active, load_initiative,
    load_work_package, now_millis, record_event,
};
use crate::error::HubError;
use crate::model::*;

fn invalid_transition(package: &WorkPackage, to: WorkPackageStatus) -> HubError {
    HubError::InvalidTransition {
        work_package_id: package.id,
        from: package.status,
        to,
    }
}

fn rework_options() -> Vec<String> {
    vec![
        "保留重试计数，返回上一阶段".to_owned(),
        "重置对应重试计数并继续开发".to_owned(),
        "取消工作包".to_owned(),
    ]
}

fn rework_advice() -> String {
    "请核对最新失败证据；仅当问题可恢复时重置对应重试计数并继续开发，否则取消工作包。".to_owned()
}

impl Hub {
    /// Delivery-seat claim. The package must be READY_FOR_DEV, the initiative
    /// ACTIVE, and the initiative must have a free delivery slot.
    pub fn claim_work_package(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        self.claim_work_package_with_harness(work_package_id, None)
    }

    /// Delivery-seat claim with an optional claiming harness attribution
    /// (`dsh_desktop`, `pi_agent`, ...). The attribution is written together
    /// with the IN_DEV transition in the same transaction; a blank value is
    /// treated as no attribution so `claimed_harness` stays NULL.
    pub fn claim_work_package_with_harness(
        &mut self,
        work_package_id: i64,
        harness: Option<&str>,
    ) -> Result<WorkPackage, HubError> {
        let claimed_harness = harness.map(str::trim).filter(|value| !value.is_empty());
        let mut events = Vec::new();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let package = load_work_package(&tx, work_package_id)?;
        let initiative = load_initiative(&tx, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        // Server-side hard routing: once an initiative snapshots an allowed
        // delivery-seat list, only those harnesses may claim its packages.
        // Anonymous claims are rejected too; legacy NULL rows stay unrestricted.
        if let Some(allowed) = initiative.delivery_harnesses.as_ref() {
            let allowed_names: Vec<&str> = allowed.iter().map(|harness| harness.as_str()).collect();
            match claimed_harness {
                Some(harness) if allowed.iter().any(|entry| entry.as_str() == harness) => {}
                Some(harness) => {
                    return Err(HubError::Forbidden(format!(
                        "delivery harness {harness:?} is not allowed to claim initiative {} (allowed: {})",
                        initiative.code,
                        allowed_names.join(", ")
                    )));
                }
                None => {
                    return Err(HubError::Forbidden(format!(
                        "anonymous claim is not allowed for initiative {}: a delivery harness in [{}] must identify itself",
                        initiative.code,
                        allowed_names.join(", ")
                    )));
                }
            }
        }
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        if package.status != WorkPackageStatus::ReadyForDev {
            return Err(invalid_transition(&package, WorkPackageStatus::InDev));
        }
        let occupied = count_delivery_slots(&tx, initiative.id)?;
        if occupied >= initiative.max_concurrency {
            return Err(HubError::ConcurrencyLimitReached {
                initiative_id: initiative.id,
                limit: initiative.max_concurrency,
            });
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, claimed_harness = ?2, last_heartbeat_at = ?3, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::InDev.as_str(),
                claimed_harness,
                now,
                work_package_id
            ],
        )?;
        let session_id = active_session_id(&tx, work_package_id, Seat::Lead)?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::WorkPackageClaimed,
            Actor::Lead,
            session_id.as_deref(),
            json!({
                "from": WorkPackageStatus::ReadyForDev.as_str(),
                "to": WorkPackageStatus::InDev.as_str(),
                "active_slots": occupied + 1,
                "max_concurrency": initiative.max_concurrency,
                "harness": claimed_harness,
            }),
        )?);
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Delivery-seat submission starts the mechanical gate. No Git command is
    /// executed here; WP-02 feeds the gate result back through the two methods
    /// below.
    pub fn submit_work_package(
        &mut self,
        work_package_id: i64,
        summary: &str,
    ) -> Result<WorkPackage, HubError> {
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
            return Err(invalid_transition(
                &package,
                WorkPackageStatus::GateChecking,
            ));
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
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::SubmissionReceived,
            Actor::Lead,
            session_id.as_deref(),
            json!({
                "summary": summary.trim(),
                "from": WorkPackageStatus::InDev.as_str(),
                "to": WorkPackageStatus::GateChecking.as_str(),
            }),
        )?);
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Record one failed mechanical-gate run. The third consecutive failure
    /// (or the configured threshold) blocks on human and opens a REWORK_BREAKER
    /// decision.
    pub fn record_gate_failure(
        &mut self,
        work_package_id: i64,
        summary: &str,
    ) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::GateChecking {
            return Err(invalid_transition(&package, WorkPackageStatus::InDev));
        }
        let failures = package
            .gate_failures
            .checked_add(1)
            .ok_or_else(|| HubError::Validation("gate_failures overflow".into()))?;
        let limit = self.config.max_gate_retries;
        let session_id = active_session_id(&tx, work_package_id, Seat::Lead)?;
        let now = now_millis();
        let summary = summary.trim();
        if failures >= limit {
            tx.execute(
                "UPDATE work_packages
                 SET gate_failures = ?1, status = ?2, blocked_from = ?3, updated_at = ?4
                 WHERE id = ?5",
                params![
                    i64::from(failures),
                    WorkPackageStatus::BlockedOnHuman.as_str(),
                    WorkPackageStatus::GateChecking.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::GateFailed,
                Actor::System,
                session_id.as_deref(),
                json!({
                    "summary": summary,
                    "failures": failures,
                    "max_gate_retries": limit,
                    "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                }),
            )?);
            let evidence = if summary.is_empty() {
                "未提供失败摘要"
            } else {
                summary
            };
            let background = format!(
                "机械门禁连续失败 {failures} 次（max_gate_retries={limit}）。最新证据：{evidence}"
            );
            open_decision_tx(
                &tx,
                initiative.id,
                work_package_id,
                DecisionKind::ReworkBreaker,
                background,
                rework_options(),
                rework_advice(),
                Some(ResolutionActionKind::ResetRetriesAndContinue),
                Actor::System,
                routed_meta(
                    DecisionTriggerSource::GateFailure,
                    package.architect_interventions,
                    self.config.max_architect_interventions,
                ),
                Some(evidence.to_owned()),
                &mut events,
            )?;
        } else {
            tx.execute(
                "UPDATE work_packages
                 SET gate_failures = ?1, status = ?2, last_heartbeat_at = ?3, updated_at = ?3
                 WHERE id = ?4",
                params![
                    i64::from(failures),
                    WorkPackageStatus::InDev.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::GateFailed,
                Actor::System,
                session_id.as_deref(),
                json!({
                    "summary": summary,
                    "failures": failures,
                    "max_gate_retries": limit,
                    "to": WorkPackageStatus::InDev.as_str(),
                }),
            )?);
        }
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Record a passing mechanical gate: reset consecutive gate failures,
    /// enter the current review round, and count one round for the active
    /// delivery-seat session.
    pub fn record_gate_passed(
        &mut self,
        work_package_id: i64,
        summary: &str,
    ) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::GateChecking {
            return Err(invalid_transition(&package, WorkPackageStatus::InReview));
        }
        let review_round = if package.review_round == 0 {
            1
        } else {
            package.review_round
        };
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages
             SET status = ?1, gate_failures = 0, review_round = ?2, updated_at = ?3
             WHERE id = ?4",
            params![
                WorkPackageStatus::InReview.as_str(),
                i64::from(review_round),
                now,
                work_package_id
            ],
        )?;
        tx.execute(
            "UPDATE session_chain
             SET rounds_in_session = rounds_in_session + 1
             WHERE work_package_id = ?1 AND seat = ?2 AND status = 'ACTIVE'",
            params![work_package_id, Seat::Lead.as_str()],
        )?;
        let session_id = active_session_id(&tx, work_package_id, Seat::Lead)?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::GatePassed,
            Actor::System,
            session_id.as_deref(),
            json!({
                "summary": summary.trim(),
                "review_round": review_round,
                "gate_failures": 0,
                "to": WorkPackageStatus::InReview.as_str(),
            }),
        )?);
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Architect rejects the current **推进轮**. If the current round is below
    /// the limit, enter the next round and return to IN_DEV; the third
    /// rejection (default) opens a REWORK_BREAKER decision.
    pub fn review_reject(
        &mut self,
        work_package_id: i64,
        comment: &str,
    ) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::InReview {
            return Err(invalid_transition(&package, WorkPackageStatus::InDev));
        }
        let limit = self.config.max_review_rounds;
        let comment = comment.trim();
        let now = now_millis();
        if package.review_round >= limit {
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, blocked_from = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![
                    WorkPackageStatus::BlockedOnHuman.as_str(),
                    WorkPackageStatus::InReview.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::ReviewRejected,
                Actor::Architect,
                None,
                json!({
                    "comment": comment,
                    "review_round": package.review_round,
                    "max_review_rounds": limit,
                    "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                }),
            )?);
            let evidence = if comment.is_empty() {
                "未提供审阅意见"
            } else {
                comment
            };
            let background = format!(
                "工作包在本轮审阅中被打回，累计 {} 轮（max_review_rounds={limit}）。最新审阅意见：{evidence}",
                package.review_round
            );
            open_decision_tx(
                &tx,
                initiative.id,
                work_package_id,
                DecisionKind::ReworkBreaker,
                background,
                rework_options(),
                rework_advice(),
                Some(ResolutionActionKind::ResetRetriesAndContinue),
                Actor::System,
                routed_meta(
                    DecisionTriggerSource::ReviewRejection,
                    package.architect_interventions,
                    self.config.max_architect_interventions,
                ),
                Some(evidence.to_owned()),
                &mut events,
            )?;
        } else {
            let next_round = package
                .review_round
                .checked_add(1)
                .ok_or_else(|| HubError::Validation("review_round overflow".into()))?;
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, review_round = ?2, last_heartbeat_at = ?3, updated_at = ?3
                 WHERE id = ?4",
                params![
                    WorkPackageStatus::InDev.as_str(),
                    i64::from(next_round),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::ReviewRejected,
                Actor::Architect,
                None,
                json!({
                    "comment": comment,
                    "review_round": package.review_round,
                    "next_round": next_round,
                    "max_review_rounds": limit,
                    "to": WorkPackageStatus::InDev.as_str(),
                }),
            )?);
        }
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Architect approves the current round. A high-risk package (whether
    /// flagged at creation or marked later) is held on human until the owner
    /// explicitly releases it; otherwise the package enters MERGING.
    pub fn approve_review(
        &mut self,
        work_package_id: i64,
        comment: &str,
    ) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::InReview {
            return Err(invalid_transition(&package, WorkPackageStatus::Merging));
        }
        let now = now_millis();
        let comment = comment.trim();
        if package.is_high_risk && !package.high_risk_released {
            tx.execute(
                "UPDATE work_packages
                 SET status = ?1, blocked_from = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![
                    WorkPackageStatus::BlockedOnHuman.as_str(),
                    WorkPackageStatus::InReview.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::ReviewApproved,
                Actor::Architect,
                None,
                json!({
                    "comment": comment,
                    "review_round": package.review_round,
                    "held_for_high_risk": true,
                    "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                }),
            )?);
            open_decision_tx(
                &tx,
                initiative.id,
                work_package_id,
                DecisionKind::HighRisk,
                "High-risk change requires explicit owner release before acceptance/merge."
                    .to_owned(),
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
                Some(comment.to_owned()).filter(|text| !text.trim().is_empty()),
                &mut events,
            )?;
        } else {
            tx.execute(
                "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
                params![WorkPackageStatus::Merging.as_str(), now, work_package_id],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::ReviewApproved,
                Actor::Architect,
                None,
                json!({
                    "comment": comment,
                    "review_round": package.review_round,
                    "held_for_high_risk": false,
                    "to": WorkPackageStatus::Merging.as_str(),
                }),
            )?);
        }
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Record a successful integration-branch merge. Only this DONE transition
    /// unlocks dependent packages whose whole prerequisite set is now DONE.
    pub fn complete_merge(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::Merging {
            return Err(invalid_transition(&package, WorkPackageStatus::Done));
        }
        let now = now_millis();
        tx.execute(
            "UPDATE work_packages SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![WorkPackageStatus::Done.as_str(), now, work_package_id],
        )?;
        events.push(record_event(
            &tx,
            initiative.id,
            Some(work_package_id),
            TimelineEventType::MergeSucceeded,
            Actor::System,
            None,
            json!({
                "from": WorkPackageStatus::Merging.as_str(),
                "to": WorkPackageStatus::Done.as_str(),
            }),
        )?);
        unlock_eligible_dependents(&tx, initiative.id, Actor::System, &mut events)?;
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Merge conflicts stay self-resolvable while the attempt counter is
    /// within the budget (default max_conflict_retries=3): each of the first
    /// three conflicts returns the package to IN_DEV with the counter
    /// incremented. Once an attempt exceeds the limit (the fourth conflict by
    /// default) the package blocks on human and opens a MERGE_CONFLICT
    /// decision.
    pub fn report_merge_conflict(
        &mut self,
        work_package_id: i64,
        detail: &str,
    ) -> Result<WorkPackage, HubError> {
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
        if package.status != WorkPackageStatus::Merging {
            return Err(invalid_transition(&package, WorkPackageStatus::InDev));
        }
        let attempts = package
            .conflict_retries
            .checked_add(1)
            .ok_or_else(|| HubError::Validation("conflict_retries overflow".into()))?;
        let limit = self.config.max_conflict_retries;
        let detail = detail.trim();
        let now = now_millis();
        if attempts > limit {
            tx.execute(
                "UPDATE work_packages
                 SET conflict_retries = ?1, status = ?2, blocked_from = ?3, updated_at = ?4
                 WHERE id = ?5",
                params![
                    i64::from(attempts),
                    WorkPackageStatus::BlockedOnHuman.as_str(),
                    WorkPackageStatus::Merging.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::MergeConflict,
                Actor::System,
                None,
                json!({
                    "detail": detail,
                    "conflict_retries": attempts,
                    "max_conflict_retries": limit,
                    "to": WorkPackageStatus::BlockedOnHuman.as_str(),
                }),
            )?);
            let evidence = if detail.is_empty() {
                "未提供冲突详情"
            } else {
                detail
            };
            let background = format!(
                "合入集成分支时冲突持续存在，已尝试 {attempts} 次（max_conflict_retries={limit}）。最新证据：{evidence}"
            );
            open_decision_tx(
                &tx,
                initiative.id,
                work_package_id,
                DecisionKind::MergeConflict,
                background,
                vec![
                    "保留冲突重试计数，返回合入阶段".to_owned(),
                    "重置冲突重试计数并继续开发".to_owned(),
                    "取消工作包".to_owned(),
                ],
                "请核对冲突证据；仅在存在明确解决路径时重置冲突重试计数并继续开发，否则取消工作包。"
                    .to_owned(),
                Some(ResolutionActionKind::ResetRetriesAndContinue),
                Actor::System,
                routed_meta(
                    DecisionTriggerSource::MergeConflict,
                    package.architect_interventions,
                    self.config.max_architect_interventions,
                ),
                Some(evidence.to_owned()),
                &mut events,
            )?;
        } else {
            tx.execute(
                "UPDATE work_packages
                 SET conflict_retries = ?1, status = ?2, last_heartbeat_at = ?3, updated_at = ?3
                 WHERE id = ?4",
                params![
                    i64::from(attempts),
                    WorkPackageStatus::InDev.as_str(),
                    now,
                    work_package_id
                ],
            )?;
            events.push(record_event(
                &tx,
                initiative.id,
                Some(work_package_id),
                TimelineEventType::MergeConflict,
                Actor::System,
                None,
                json!({
                    "detail": detail,
                    "conflict_retries": attempts,
                    "max_conflict_retries": limit,
                    "to": WorkPackageStatus::InDev.as_str(),
                }),
            )?);
        }
        let updated = load_work_package(&tx, work_package_id)?;
        tx.commit()?;
        self.dispatch(&events);
        Ok(updated)
    }

    /// Progress heartbeat for an IN_DEV package. Only the monotonic heartbeat
    /// timestamp is updated; the stall watchdog compares against it.
    pub fn record_heartbeat(&mut self, work_package_id: i64) -> Result<WorkPackage, HubError> {
        let now = now_millis();
        let changed = self
            .conn
            .prepare_cached(
                "UPDATE work_packages
                    SET last_heartbeat_at = ?1, updated_at = ?1
                  WHERE id = ?2
                    AND status = 'IN_DEV'
                    AND EXISTS (
                        SELECT 1 FROM initiatives
                         WHERE initiatives.id = work_packages.initiative_id
                           AND initiatives.status = 'ACTIVE'
                    )",
            )?
            .execute(params![now, work_package_id])?;
        if changed == 1 {
            return load_work_package(&self.conn, work_package_id);
        }
        // Preserve the precise domain error for paused packages/initiatives;
        // this branch is cold (only rejected or unknown heartbeats).
        let package = load_work_package(&self.conn, work_package_id)?;
        let initiative = load_initiative(&self.conn, package.initiative_id)?;
        ensure_initiative_active(&initiative)?;
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused { work_package_id });
        }
        if package.status != WorkPackageStatus::InDev {
            return Err(invalid_transition(&package, WorkPackageStatus::InDev));
        }
        Err(HubError::Validation(
            "work package heartbeat could not be persisted".into(),
        ))
    }

    /// Cumulative architect adjudication rounds across every initiative.
    ///
    /// Each recorded `review_approved` / `review_rejected` event is one round.
    /// Counting persisted events keeps the total across server restarts and
    /// across work packages; a retried `approve` that resumes an existing
    /// merge emits no second event, so it is not counted twice. The returned
    /// hint becomes `true` once the total reaches
    /// `architect_rotate_hint_rounds`.
    pub fn architect_review_progress(&self) -> Result<(u32, bool), HubError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM timeline_events
              WHERE event_type IN ('review_approved', 'review_rejected')
                AND actor = 'architect'",
            [],
            |row| row.get(0),
        )?;
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        let rotate_hint = count >= self.config.architect_rotate_hint_rounds;
        Ok((count, rotate_hint))
    }
}
