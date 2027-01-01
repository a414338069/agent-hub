mod common;

use std::time::Duration;

use agent_hub::*;
use common::*;
use rusqlite::{Connection, params};
use serde_json::json;

fn force_counters(t: &TestHub, work_package_id: i64, gate: u32, review: u32, conflict: u32) {
    let conn = Connection::open(&t.path).expect("open raw database");
    conn.busy_timeout(Duration::from_secs(2))
        .expect("busy timeout");
    conn.execute(
        "UPDATE work_packages
         SET gate_failures = ?1, review_round = ?2, conflict_retries = ?3
         WHERE id = ?4",
        params![gate, review, conflict, work_package_id],
    )
    .expect("seed counter history");
}

/// Drives a package through the default conflict budget: the first three
/// conflicts keep returning to IN_DEV, the fourth blocks on human and opens a
/// MERGE_CONFLICT decision.
fn report_blocking_merge_conflict(t: &mut TestHub, work_package_id: i64, evidence: &str) {
    for attempt in 1..=3_u32 {
        let _ = t
            .submit_work_package(work_package_id, &format!("s{attempt}"))
            .unwrap();
        let _ = t
            .record_gate_passed(work_package_id, &format!("g{attempt}"))
            .unwrap();
        let _ = t
            .approve_review(work_package_id, &format!("ok{attempt}"))
            .unwrap();
        let conflict = t
            .report_merge_conflict(work_package_id, &format!("c{attempt}"))
            .unwrap();
        assert_eq!(conflict.status, WorkPackageStatus::InDev);
        assert_eq!(conflict.blocked_from, None);
        assert_eq!(conflict.conflict_retries, attempt);
        assert!(t
            .open_decision_for_work_package(work_package_id)
            .unwrap()
            .is_none());
    }
    let _ = t
        .submit_work_package(work_package_id, "s4")
        .unwrap();
    let _ = t
        .record_gate_passed(work_package_id, "g4")
        .unwrap();
    let _ = t
        .approve_review(work_package_id, "ok4")
        .unwrap();
    let conflict = t
        .report_merge_conflict(work_package_id, evidence)
        .unwrap();
    assert_eq!(conflict.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(conflict.blocked_from, Some(WorkPackageStatus::Merging));
    assert_eq!(conflict.conflict_retries, 4);
}

fn resolved_event(t: &TestHub, work_package_id: i64, decision_id: i64) -> TimelineEvent {
    t.timeline_for_work_package(work_package_id)
        .expect("timeline")
        .into_iter()
        .rev()
        .find(|event| {
            event.event_type == TimelineEventType::DecisionResolved
                && event.payload["decision_id"] == json!(decision_id)
        })
        .expect("decision_resolved event")
}

#[test]
fn accepted_gate_breaker_resumes_dev_with_fresh_heartbeat_and_can_pass_gate() {
    for (action, comment) in [
        (ResolutionAction::AcceptAdvice, Some("采纳建议，继续修复")),
        (
            ResolutionAction::Directive,
            Some("按批示回到开发并继续门禁"),
        ),
    ] {
        let mut t = TestHub::new();
        let (_initiative, package) = create_initiative_with_package(&mut t.hub);
        let claimed = t.claim_work_package(package.id).expect("claim");
        let original_heartbeat = claimed.last_heartbeat_at.expect("claim heartbeat");
        for attempt in 1..=3_u32 {
            let _ = t
                .submit_work_package(package.id, &format!("门禁提交 {attempt}"))
                .expect("submit");
            let failed = t
                .record_gate_failure(package.id, &format!("门禁失败证据 {attempt}"))
                .expect("record gate failure");
            if attempt < 3 {
                assert_eq!(failed.status, WorkPackageStatus::InDev);
            } else {
                assert_eq!(failed.status, WorkPackageStatus::BlockedOnHuman);
                assert_eq!(failed.blocked_from, Some(WorkPackageStatus::GateChecking));
                assert_eq!(failed.gate_failures, 3);
            }
        }
        let decision = t
            .open_decision_for_work_package(package.id)
            .expect("lookup decision")
            .expect("open rework breaker");
        assert_eq!(decision.kind, DecisionKind::ReworkBreaker);
        assert_eq!(
            decision.recommended_action,
            Some(ResolutionActionKind::ResetRetriesAndContinue)
        );
        assert_eq!(
            decision.options,
            vec![
                "保留重试计数，返回上一阶段",
                "重置对应重试计数并继续开发",
                "取消工作包",
            ]
        );
        assert_eq!(
            decision.architect_advice,
            "请核对最新失败证据；仅当问题可恢复时重置对应重试计数并继续开发，否则取消工作包。"
        );
        assert!(
            decision
                .background
                .starts_with("机械门禁连续失败 3 次（max_gate_retries=3）。最新证据："),
            "{}",
            decision.background
        );
        assert!(
            decision.background.contains("门禁失败证据 3"),
            "{}",
            decision.background
        );

        let expected_action = action.kind();
        std::thread::sleep(Duration::from_millis(15));
        let resolved = t
            .resolve_decision(decision.id, action, comment)
            .expect("owner accepts advice or gives directive");
        assert_eq!(resolved.status, DecisionStatus::Resolved);
        assert_eq!(
            resolved.recommended_action,
            Some(ResolutionActionKind::ResetRetriesAndContinue),
            "recommendation remains the creation-time snapshot"
        );
        assert_eq!(resolved.resolution_action, Some(expected_action));

        let restored = t.get_work_package(package.id).unwrap();
        assert_eq!(restored.status, WorkPackageStatus::InDev);
        assert_eq!(restored.blocked_from, None);
        assert_eq!(
            restored.gate_failures, 3,
            "accept/directive does not reset counters"
        );
        assert_eq!(restored.review_round, 0);
        assert_eq!(restored.conflict_retries, 0);
        assert!(
            restored.last_heartbeat_at.unwrap() > original_heartbeat,
            "returning to IN_DEV must refresh the stale heartbeat"
        );

        // The package is unstuck: another submit is accepted, and a passing
        // gate clears its consecutive failures and advances to review.
        let submitted = t
            .submit_work_package(package.id, "解除阻塞后再次提交")
            .expect("submit after gate breaker recovery");
        assert_eq!(submitted.status, WorkPackageStatus::GateChecking);
        let reviewed = t
            .record_gate_passed(package.id, "修复后门禁通过")
            .expect("gate passes after recovery");
        assert_eq!(reviewed.status, WorkPackageStatus::InReview);
        assert_eq!(reviewed.gate_failures, 0);
        assert_eq!(reviewed.review_round, 1);
    }
}

#[test]
fn gate_breaker_reset_clears_only_gate_failures_and_records_counter_names() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    for attempt in 1..=3_u32 {
        let _ = t.submit_work_package(wp.id, "提交门禁").unwrap();
        let _ = t
            .record_gate_failure(wp.id, &format!("门禁失败 {attempt}"))
            .unwrap();
    }
    let decision = t.open_decision_for_work_package(wp.id).unwrap().unwrap();
    assert!(decision.background.contains("机械门禁"));
    assert!(!decision.background.contains("Mechanical gate"));
    assert!(
        !decision
            .options
            .iter()
            .any(|option| option.contains("Reset retry counters"))
    );
    force_counters(&t, wp.id, 7, 5, 4);

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("只重置门禁失败次数"),
        )
        .unwrap();
    assert!(resolved.resolved_at.is_some());
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.gate_failures, 0, "gate budget reset");
    assert_eq!(restored.review_round, 5, "review history preserved");
    assert_eq!(restored.conflict_retries, 4, "conflict budget preserved");
    let event = resolved_event(&t, wp.id, decision.id);
    assert_eq!(
        event.payload["reset_counters"],
        json!(["gate_failures", "architect_interventions"])
    );
    assert_eq!(event.payload["status"], "IN_DEV");
}

#[test]
fn review_breaker_reset_clears_only_review_round_and_preserves_other_counters() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    for round in 1..=3_u32 {
        let _ = t.submit_work_package(wp.id, "提交审阅").unwrap();
        let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
        let rejected = t
            .review_reject(wp.id, &format!("审阅打回 {round}"))
            .unwrap();
        if round == 3 {
            assert_eq!(rejected.status, WorkPackageStatus::BlockedOnHuman);
            assert_eq!(rejected.blocked_from, Some(WorkPackageStatus::InReview));
        }
    }
    let decision = t.open_decision_for_work_package(wp.id).unwrap().unwrap();
    assert_eq!(decision.kind, DecisionKind::ReworkBreaker);
    assert_eq!(
        decision.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert!(
        decision.background.starts_with(
            "工作包在本轮审阅中被打回，累计 3 轮（max_review_rounds=3）。最新审阅意见："
        ),
        "{}",
        decision.background
    );
    assert!(
        decision.background.contains("审阅打回 3"),
        "{}",
        decision.background
    );
    assert!(!decision.background.contains("Review rejected"));
    force_counters(&t, wp.id, 7, 5, 4);

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("只重置审阅轮次"),
        )
        .unwrap();
    assert_eq!(
        resolved.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.review_round, 0, "review budget reset");
    assert_eq!(restored.gate_failures, 7, "gate history preserved");
    assert_eq!(restored.conflict_retries, 4, "conflict budget preserved");
    let event = resolved_event(&t, wp.id, decision.id);
    assert_eq!(
        event.payload["reset_counters"],
        json!(["review_round", "architect_interventions"])
    );
}

#[test]
fn merge_conflict_copy_is_chinese_and_reset_clears_only_conflict_budget() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");

    // Default max_conflict_retries=3: the first three conflicts stay
    // self-resolvable and return to IN_DEV without opening a decision.
    for attempt in 1..=3_u32 {
        let _ = t
            .submit_work_package(wp.id, &format!("第 {attempt} 次提交"))
            .unwrap();
        let _ = t
            .record_gate_passed(wp.id, &format!("第 {attempt} 次门禁"))
            .unwrap();
        let merging = t
            .approve_review(wp.id, &format!("第 {attempt} 次审阅"))
            .unwrap();
        assert_eq!(merging.status, WorkPackageStatus::Merging);
        assert_eq!(merging.conflict_retries, attempt - 1);
        let conflict = t
            .report_merge_conflict(wp.id, &format!("第 {attempt} 次冲突"))
            .unwrap();
        assert_eq!(conflict.status, WorkPackageStatus::InDev);
        assert_eq!(conflict.blocked_from, None);
        assert_eq!(conflict.conflict_retries, attempt);
        assert!(
            t.open_decision_for_work_package(wp.id).unwrap().is_none(),
            "conflict {attempt} within the default budget must not open a decision"
        );
    }

    let _ = t.submit_work_package(wp.id, "冲突自解后提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "再次门禁通过").unwrap();
    let _ = t.approve_review(wp.id, "再次审阅通过").unwrap();
    let fourth = t.report_merge_conflict(wp.id, "同一文件重复冲突").unwrap();
    assert_eq!(fourth.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(fourth.blocked_from, Some(WorkPackageStatus::Merging));
    assert_eq!(fourth.conflict_retries, 4);
    let decision = t.open_decision_for_work_package(wp.id).unwrap().unwrap();
    assert_eq!(decision.kind, DecisionKind::MergeConflict);
    assert_eq!(
        decision.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert_eq!(
        decision.background,
        "合入集成分支时冲突持续存在，已尝试 4 次（max_conflict_retries=3）。最新证据：同一文件重复冲突"
    );
    assert_eq!(
        decision.options,
        vec![
            "保留冲突重试计数，返回合入阶段",
            "重置冲突重试计数并继续开发",
            "取消工作包",
        ]
    );
    assert_eq!(
        decision.architect_advice,
        "请核对冲突证据；仅在存在明确解决路径时重置冲突重试计数并继续开发，否则取消工作包。"
    );
    force_counters(&t, wp.id, 7, 5, 4);

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("只重置冲突重试"),
        )
        .unwrap();
    assert_eq!(
        resolved.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.conflict_retries, 0, "conflict budget reset");
    assert_eq!(restored.gate_failures, 7, "gate history preserved");
    assert_eq!(restored.review_round, 5, "review history preserved");
    let event = resolved_event(&t, wp.id, decision.id);
    assert_eq!(
        event.payload["reset_counters"],
        json!(["conflict_retries", "architect_interventions"])
    );
}

#[test]
fn anomaly_copy_is_chinese_and_reset_is_limited_to_its_redline_budget() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    let decision = t
        .report_execution_anomaly(wp.id, AnomalyKind::Error, "执行端错误 E-42")
        .unwrap();
    assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
    assert_eq!(
        decision.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert_eq!(decision.background, "执行异常（error）：执行端错误 E-42");
    assert_eq!(
        decision.options,
        vec![
            "不重置重试计数，返回开发继续处理",
            "重置对应重试计数并继续开发",
            "取消工作包",
        ]
    );
    assert_eq!(
        decision.architect_advice,
        "请先核对执行证据；仅在确认问题可恢复时重置对应重试计数并继续，否则取消工作包。"
    );
    force_counters(&t, wp.id, 7, 5, 4);

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("异常恢复后继续"),
        )
        .unwrap();
    assert_eq!(
        resolved.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
    // EXECUTION_ANOMALY + RESET_RETRIES_AND_CONTINUE is a pure availability
    // recovery: every counter (including review_round) is preserved and only
    // the heartbeat is refreshed.
    assert_eq!(restored.review_round, 5);
    assert_eq!(restored.gate_failures, 7);
    assert_eq!(restored.conflict_retries, 4);
    let event = resolved_event(&t, wp.id, decision.id);
    assert_eq!(
        event.payload["reset_counters"],
        json!(["architect_interventions"])
    );
}

#[test]
fn caller_supplied_blueprint_decision_has_no_invented_recommendation() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let decision = t
        .escalate_blueprint(
            package.id,
            Seat::Architect,
            "蓝图未覆盖该边界",
            vec!["扩展现有方案".into(), "取消该工作包".into()],
            "请主人在扩展方案与取消之间裁定。",
        )
        .unwrap();
    assert_eq!(decision.kind, DecisionKind::BlueprintBoundary);
    assert_eq!(decision.recommended_action, None);
    let json = serde_json::to_value(&decision).unwrap();
    assert!(
        json.get("recommended_action").is_some(),
        "field is explicitly serialized"
    );
    assert!(json["recommended_action"].is_null());
    assert_eq!(json["background"], "蓝图未覆盖该边界");
}

fn force_interventions(t: &TestHub, work_package_id: i64, interventions: u32) {
    let conn = Connection::open(&t.path).expect("open raw database");
    conn.busy_timeout(Duration::from_secs(2))
        .expect("busy timeout");
    conn.execute(
        "UPDATE work_packages SET architect_interventions = ?1 WHERE id = ?2",
        params![interventions, work_package_id],
    )
    .expect("seed architect interventions");
}

fn trigger_gate_breaker(t: &mut TestHub, work_package_id: i64, round: u32) -> Decision {
    for attempt in 1..=3_u32 {
        let _ = t
            .submit_work_package(work_package_id, &format!("提交 {round}-{attempt}"))
            .expect("submit");
        let failed = t
            .record_gate_failure(work_package_id, &format!("门禁失败 {round}-{attempt}"))
            .expect("record gate failure");
        if attempt < 3 {
            assert_eq!(failed.status, WorkPackageStatus::InDev);
        } else {
            assert_eq!(failed.status, WorkPackageStatus::BlockedOnHuman);
        }
    }
    t.open_decision_for_work_package(work_package_id)
        .expect("lookup open decision")
        .expect("gate breaker decision")
}

#[test]
fn technical_failures_route_to_architect_within_budget_then_escalate_to_owner() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");

    let first = trigger_gate_breaker(&mut t, wp.id, 1);
    assert_eq!(first.kind, DecisionKind::ReworkBreaker);
    assert_eq!(
        first.trigger_source,
        Some(DecisionTriggerSource::GateFailure)
    );
    assert_eq!(first.owner_tier, OwnerTier::Architect);
    assert_eq!(first.escalated_from_tier, None);
    assert_eq!(first.escalated_at, None);
    assert_eq!(first.resolved_by, None);
    assert_eq!(first.raw_evidence.as_deref(), Some("门禁失败 1-3"));
    assert_eq!(
        t.get_work_package(wp.id).unwrap().architect_interventions,
        0,
        "creating a decision does not consume intervention budget"
    );

    // Missing comment is rejected without consuming the budget.
    let error = t
        .architect_resolve_decision(first.id, ResolutionAction::ResetRetriesAndContinue, None)
        .expect_err("comment is mandatory");
    assert!(matches!(error, HubError::CommentRequired { .. }), "{error}");
    // Action whitelist: REWORK_BREAKER only allows RESET_RETRIES_AND_CONTINUE.
    let error = t
        .architect_resolve_decision(first.id, ResolutionAction::Directive, Some("直接指令"))
        .expect_err("directive is not allowed");
    assert!(matches!(error, HubError::Forbidden(_)), "{error}");
    assert_eq!(
        t.get_work_package(wp.id).unwrap().architect_interventions,
        0
    );

    let resolved = t
        .architect_resolve_decision(
            first.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("按指引修复环境后继续"),
        )
        .expect("architect resolves within budget");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(resolved.resolved_by, Some(Actor::Architect));
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.gate_failures, 0);
    assert_eq!(restored.architect_interventions, 1);

    let second = trigger_gate_breaker(&mut t, wp.id, 2);
    assert_eq!(second.owner_tier, OwnerTier::Architect);
    let resolved = t
        .architect_resolve_decision(
            second.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("第二次自主处置"),
        )
        .expect("second intervention");
    assert_eq!(resolved.resolved_by, Some(Actor::Architect));
    assert_eq!(t.get_work_package(wp.id).unwrap().architect_interventions, 2);

    // Budget exhausted: created directly as HUMAN with escalated_from_tier.
    let third = trigger_gate_breaker(&mut t, wp.id, 3);
    assert_eq!(third.owner_tier, OwnerTier::Human);
    assert_eq!(third.escalated_from_tier, Some(OwnerTier::Architect));
    assert!(third.escalated_at.is_some());
    let error = t
        .architect_resolve_decision(
            third.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("超限"),
        )
        .expect_err("over limit must be forbidden");
    assert!(matches!(error, HubError::Forbidden(_)), "{error}");
    assert_eq!(t.get_work_package(wp.id).unwrap().architect_interventions, 2);

    let owner_resolved = t
        .resolve_decision(
            third.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人重置"),
        )
        .expect("owner resolves any tier");
    assert_eq!(owner_resolved.resolved_by, Some(Actor::Owner));
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.architect_interventions, 0);
    assert_eq!(restored.gate_failures, 0);

    let fourth = trigger_gate_breaker(&mut t, wp.id, 4);
    assert_eq!(
        fourth.owner_tier,
        OwnerTier::Architect,
        "owner reset restores the architect budget"
    );
}

#[test]
fn owner_reset_and_blueprint_update_clear_architect_interventions() {
    let mut t = TestHub::new();
    let (initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    force_interventions(&t, wp.id, 2);

    let decision = t
        .escalate_blueprint(
            wp.id,
            Seat::Lead,
            "蓝图未覆盖新的权限边界",
            vec!["扩展蓝图".into(), "取消工作包".into()],
            "请主人决定是否扩围。",
        )
        .expect("blueprint decision");
    assert_eq!(decision.owner_tier, OwnerTier::Human);
    assert_eq!(
        decision.trigger_source,
        Some(DecisionTriggerSource::BlueprintBoundary)
    );
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::UpdateBlueprint {
                blueprint_markdown: "# 蓝图 v2\n允许扩围".into(),
            },
            Some("批准扩围"),
        )
        .expect("owner updates blueprint");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(resolved.resolved_by, Some(Actor::Owner));
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.architect_interventions, 0);
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(t.get_initiative(initiative.id).unwrap().blueprint_version, 2);
}

#[test]
fn human_only_triggers_never_allow_architect_resolution() {
    let mut t = TestHub::new();

    let (_i1, p1) = create_initiative_with_package(&mut t.hub);
    let wp1 = t.claim_work_package(p1.id).unwrap();
    let blueprint = t
        .escalate_blueprint(
            wp1.id,
            Seat::Architect,
            "蓝图未覆盖",
            vec!["方案A".into()],
            "请主人定夺",
        )
        .unwrap();
    assert_eq!(blueprint.owner_tier, OwnerTier::Human);
    assert!(matches!(
        t.architect_resolve_decision(
            blueprint.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("越权")
        )
        .unwrap_err(),
        HubError::Forbidden(_)
    ));

    let (_i2, p2) = create_initiative_with_package(&mut t.hub);
    let wp2 = t.claim_work_package(p2.id).unwrap();
    let risk = t.mark_high_risk(wp2.id, "touches auth").unwrap();
    assert_eq!(risk.owner_tier, OwnerTier::Human);
    assert_eq!(risk.trigger_source, Some(DecisionTriggerSource::HighRisk));
    assert!(matches!(
        t.architect_resolve_decision(
            risk.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("越权")
        )
        .unwrap_err(),
        HubError::Forbidden(_)
    ));

    let (_i3, p3) = create_initiative_with_package(&mut t.hub);
    let wp3 = t.claim_work_package(p3.id).unwrap();
    let blocked = t
        .report_execution_anomaly(wp3.id, AnomalyKind::Blocked, "等待 DSH 弹窗确认")
        .unwrap();
    assert_eq!(blocked.owner_tier, OwnerTier::Human);
    assert_eq!(
        blocked.trigger_source,
        Some(DecisionTriggerSource::ExecutionAnomalyBlocked)
    );
    assert!(matches!(
        t.architect_resolve_decision(blocked.id, ResolutionAction::Directive, Some("越权"))
            .unwrap_err(),
        HubError::Forbidden(_)
    ));

    let (_i4, p4) = create_initiative_with_package(&mut t.hub);
    let wp4 = t.claim_work_package(p4.id).unwrap();
    for round in 1..=3_u32 {
        let _ = t.submit_work_package(wp4.id, "提交审阅").unwrap();
        let _ = t.record_gate_passed(wp4.id, "门禁通过").unwrap();
        let _ = t
            .review_reject(wp4.id, &format!("审阅打回 {round}"))
            .unwrap();
    }
    let review = t.open_decision_for_work_package(wp4.id).unwrap().unwrap();
    assert_eq!(review.owner_tier, OwnerTier::Human);
    assert_eq!(
        review.trigger_source,
        Some(DecisionTriggerSource::ReviewRejection)
    );
    assert!(matches!(
        t.architect_resolve_decision(
            review.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("越权")
        )
        .unwrap_err(),
        HubError::Forbidden(_)
    ));

    for package in [wp1, wp2, wp3, wp4] {
        assert_eq!(
            t.get_work_package(package.id).unwrap().architect_interventions,
            0
        );
    }
}

#[test]
fn architect_handles_error_and_timeout_and_can_escalate_in_place_with_human_brief() {
    let mut t = TestHub::new();
    let (_i1, p1) = create_initiative_with_package(&mut t.hub);
    let wp1 = t.claim_work_package(p1.id).unwrap();
    let error_decision = t
        .report_execution_anomaly(wp1.id, AnomalyKind::Error, "E-1")
        .unwrap();
    assert_eq!(error_decision.owner_tier, OwnerTier::Architect);
    assert_eq!(
        error_decision.trigger_source,
        Some(DecisionTriggerSource::ExecutionAnomalyError)
    );
    let resolved = t
        .architect_resolve_decision(
            error_decision.id,
            ResolutionAction::Directive,
            Some("检查环境后继续"),
        )
        .expect("execution anomaly allows DIRECTIVE");
    assert_eq!(resolved.resolved_by, Some(Actor::Architect));
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::Directive)
    );
    let after_error = t.get_work_package(wp1.id).unwrap();
    assert_eq!(after_error.status, WorkPackageStatus::InDev);
    assert_eq!(after_error.architect_interventions, 1);

    // Timeout uses the same technical routing; RESET keeps every counter.
    force_counters(&t, wp1.id, 0, 5, 4);
    let timeout_decision = t
        .report_execution_anomaly(wp1.id, AnomalyKind::Timeout, "超时")
        .unwrap();
    assert_eq!(timeout_decision.owner_tier, OwnerTier::Architect);
    assert_eq!(
        timeout_decision.trigger_source,
        Some(DecisionTriggerSource::ExecutionAnomalyTimeout)
    );
    let _ = t
        .architect_resolve_decision(
            timeout_decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("继续"),
        )
        .unwrap();
    let after_timeout = t.get_work_package(wp1.id).unwrap();
    assert_eq!(after_timeout.review_round, 5);
    assert_eq!(after_timeout.gate_failures, 0);
    assert_eq!(after_timeout.conflict_retries, 4);
    assert_eq!(after_timeout.architect_interventions, 2);

    // In-place escalation on a fresh package.
    let (_i2, p2) = create_initiative_with_package(&mut t.hub);
    let wp2 = t.claim_work_package(p2.id).unwrap();
    let decision = t
        .report_execution_anomaly(wp2.id, AnomalyKind::Error, "需要主人拍板的错")
        .unwrap();
    assert_eq!(decision.owner_tier, OwnerTier::Architect);
    let escalated = t
        .escalate_decision_to_human(
            decision.id,
            HumanEscalationInput {
                summary: Some("构建环境坏了".into()),
                impact: Some("工作包无法继续".into()),
                why_human: Some("需要主人修改 CI".into()),
                option_effects: Some(json!({"修复 CI": "恢复推进", "取消": "停止交付"})),
                options: Some(vec!["修复 CI".into(), "取消".into()]),
                architect_advice: Some("建议修复 CI".into()),
                comment: None,
            },
        )
        .expect("architect escalates");
    assert_eq!(escalated.status, DecisionStatus::Open);
    assert_eq!(escalated.owner_tier, OwnerTier::Human);
    assert_eq!(escalated.escalated_from_tier, Some(OwnerTier::Architect));
    assert!(escalated.escalated_at.is_some());
    assert_eq!(
        escalated.options,
        vec!["修复 CI".to_owned(), "取消".to_owned()]
    );
    assert_eq!(escalated.architect_advice, "建议修复 CI");
    let brief = escalated.human_brief.as_ref().expect("human brief");
    assert_eq!(brief["summary"], "构建环境坏了");
    assert_eq!(brief["impact"], "工作包无法继续");
    assert_eq!(brief["why_human"], "需要主人修改 CI");
    assert_eq!(brief["option_effects"]["修复 CI"], "恢复推进");
    assert_eq!(
        t.get_work_package(wp2.id).unwrap().architect_interventions,
        0,
        "escalation itself does not consume an intervention"
    );
    let event = t
        .timeline_for_work_package(wp2.id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|event| {
            event.event_type == TimelineEventType::DecisionEscalatedToHuman
                && event.payload["decision_id"] == json!(decision.id)
        })
        .expect("decision_escalated_to_human event");
    assert_eq!(event.actor, Actor::Architect);
    assert_eq!(event.payload["owner_tier"], "HUMAN");
    assert_eq!(event.payload["escalated_from_tier"], "ARCHITECT");
    assert_eq!(event.payload["human_brief"]["summary"], "构建环境坏了");

    // Once HUMAN, neither the architect route nor a second escalation works.
    assert!(matches!(
        t.architect_resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("越权")
        )
        .unwrap_err(),
        HubError::Forbidden(_)
    ));
    assert!(matches!(
        t.escalate_decision_to_human(decision.id, HumanEscalationInput::default())
            .unwrap_err(),
        HubError::Forbidden(_)
    ));
    let owner_resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人已处理"),
        )
        .expect("owner resolves escalated decision");
    assert_eq!(owner_resolved.resolved_by, Some(Actor::Owner));
    assert_eq!(owner_resolved.owner_tier, OwnerTier::Human);

    // Minimal escalation input still produces a populated, honest brief.
    let (_i3, p3) = create_initiative_with_package(&mut t.hub);
    let wp3 = t.claim_work_package(p3.id).unwrap();
    let decision = t
        .report_execution_anomaly(wp3.id, AnomalyKind::Error, "环境权限不足")
        .unwrap();
    let escalated = t
        .escalate_decision_to_human(
            decision.id,
            HumanEscalationInput {
                comment: Some("需要主人检查宿主机权限".into()),
                ..HumanEscalationInput::default()
            },
        )
        .unwrap();
    let brief = escalated.human_brief.as_ref().unwrap();
    assert_eq!(brief["summary"], "需要主人检查宿主机权限");
    assert!(brief["impact"].as_str().unwrap().contains(&wp3.code));
    assert!(brief["why_human"].as_str().is_some_and(|text| !text.is_empty()));
    assert!(brief.get("option_effects").is_none());
}

#[test]
fn stall_watchdog_uses_timeout_routing_and_escalates_after_budget() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();

    let first = t
        .detect_stall(wp.id, i64::MAX / 2)
        .unwrap()
        .expect("stall decision");
    assert_eq!(first.kind, DecisionKind::ExecutionAnomaly);
    assert_eq!(
        first.trigger_source,
        Some(DecisionTriggerSource::ExecutionAnomalyTimeout)
    );
    assert_eq!(first.owner_tier, OwnerTier::Architect);
    assert!(first
        .raw_evidence
        .as_deref()
        .unwrap()
        .contains("stall_timeout_minutes"));
    let _ = t
        .architect_resolve_decision(
            first.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("恢复心跳后继续"),
        )
        .unwrap();
    let second = t
        .detect_stall(wp.id, i64::MAX / 2)
        .unwrap()
        .expect("second stall decision");
    assert_eq!(second.owner_tier, OwnerTier::Architect);
    let _ = t
        .architect_resolve_decision(
            second.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("第二次恢复"),
        )
        .unwrap();
    let third = t
        .detect_stall(wp.id, i64::MAX / 2)
        .unwrap()
        .expect("third stall decision");
    assert_eq!(third.owner_tier, OwnerTier::Human);
    assert_eq!(third.escalated_from_tier, Some(OwnerTier::Architect));
}

#[test]
fn merge_conflict_directive_and_architect_reset_return_to_in_dev() {
    // Owner DIRECTIVE on a MERGE_CONFLICT must resume IN_DEV, not MERGING.
    let mut t = TestHub::new();
    let (_i1, p1) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(p1.id).unwrap();
    let _ = report_blocking_merge_conflict(&mut t, wp.id, "c4");
    let decision = t.open_decision_for_work_package(wp.id).unwrap().unwrap();
    assert_eq!(decision.kind, DecisionKind::MergeConflict);
    assert_eq!(decision.owner_tier, OwnerTier::Architect);
    assert_eq!(
        decision.trigger_source,
        Some(DecisionTriggerSource::MergeConflict)
    );
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::Directive,
            Some("在 worktree 解冲突后继续开发"),
        )
        .expect("owner directive");
    assert_eq!(resolved.resolved_by, Some(Actor::Owner));
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(
        restored.status,
        WorkPackageStatus::InDev,
        "DIRECTIVE on MERGE_CONFLICT returns to IN_DEV"
    );
    assert_eq!(restored.blocked_from, None);
    assert_eq!(restored.conflict_retries, 4);

    // Architect RESET on a fresh MERGE_CONFLICT clears only conflict budget.
    let (_i2, p2) = create_initiative_with_package(&mut t.hub);
    let wp2 = t.claim_work_package(p2.id).unwrap();
    let _ = report_blocking_merge_conflict(&mut t, wp2.id, "c4");
    let decision = t.open_decision_for_work_package(wp2.id).unwrap().unwrap();
    assert_eq!(decision.owner_tier, OwnerTier::Architect);
    force_counters(&t, wp2.id, 7, 5, 4);
    let resolved = t
        .architect_resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("按冲突证据解冲突"),
        )
        .expect("architect resolves merge conflict");
    assert_eq!(resolved.resolved_by, Some(Actor::Architect));
    let restored = t.get_work_package(wp2.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.conflict_retries, 0);
    assert_eq!(restored.gate_failures, 7);
    assert_eq!(restored.review_round, 5);
    assert_eq!(restored.architect_interventions, 1);
}

#[test]
fn architect_budget_is_checked_atomically_at_resolution_time() {
    let mut t = TestHub::with_config(HubConfig {
        max_architect_interventions: 1,
        ..HubConfig::default()
    });
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();
    let decision = t
        .report_execution_anomaly(wp.id, AnomalyKind::Error, "boom")
        .unwrap();
    assert_eq!(decision.owner_tier, OwnerTier::Architect);
    // Simulate the budget being consumed after the decision was created.
    force_interventions(&t, wp.id, 1);
    let error = t
        .architect_resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("继续"),
        )
        .expect_err("resolution time budget check");
    assert!(matches!(error, HubError::Forbidden(_)), "{error}");
    assert_eq!(t.get_work_package(wp.id).unwrap().architect_interventions, 1);
    assert_eq!(t.get_decision(decision.id).unwrap().status, DecisionStatus::Open);

    // The owner can still resolve, and that reset clears the budget.
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人接管"),
        )
        .expect("owner resolves");
    assert_eq!(resolved.resolved_by, Some(Actor::Owner));
    assert_eq!(t.get_work_package(wp.id).unwrap().architect_interventions, 0);
}
