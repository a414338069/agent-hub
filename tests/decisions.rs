mod common;

use agent_hub::*;
use common::*;

#[test]
fn mechanical_gate_fails_three_times_blocks_and_owner_reset_restores_dev() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    assert_eq!(wp.status, WorkPackageStatus::InDev);

    for attempt in 1..=2 {
        let submitted = t.submit_work_package(wp.id, "提交交工单").expect("submit");
        assert_eq!(submitted.status, WorkPackageStatus::GateChecking);
        let failed = t
            .record_gate_failure(wp.id, &format!("门禁失败 {attempt}"))
            .expect("record failure");
        assert_eq!(failed.status, WorkPackageStatus::InDev);
        assert_eq!(failed.gate_failures, attempt);
        assert_eq!(failed.review_round, 0);
        assert!(t.open_decision_for_work_package(wp.id).unwrap().is_none());
    }
    let _ = t
        .submit_work_package(wp.id, "第三次提交交工单")
        .expect("third submit");
    let blocked = t
        .record_gate_failure(wp.id, "第三次门禁失败")
        .expect("third failure");
    assert_eq!(blocked.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(blocked.blocked_from, Some(WorkPackageStatus::GateChecking));
    assert_eq!(blocked.gate_failures, 3);
    assert_eq!(blocked.review_round, 0);
    let decision = t
        .open_decision_for_work_package(wp.id)
        .expect("lookup decision")
        .expect("open decision");
    assert_eq!(decision.kind, DecisionKind::ReworkBreaker);
    assert_eq!(decision.status, DecisionStatus::Open);
    assert_eq!(decision.code, "DEC-001");
    assert!(decision.background.contains("机械门禁"));
    assert!(!decision.background.contains("Mechanical gate"));
    assert!(!decision.options.is_empty());
    assert!(!decision.architect_advice.is_empty());

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人裁定：允许重置后继续"),
        )
        .expect("resolve gate breaker");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
    assert_eq!(restored.gate_failures, 0);
    assert_eq!(restored.review_round, 0);
    assert_eq!(restored.conflict_retries, 0);
    assert!(t.open_decision_for_work_package(wp.id).unwrap().is_none());

    let _ = t
        .submit_work_package(wp.id, "重置后再次提交")
        .expect("submit after reset");
    let reviewed = t
        .record_gate_passed(wp.id, "门禁通过")
        .expect("gate passed");
    assert_eq!(reviewed.status, WorkPackageStatus::InReview);
    assert_eq!(reviewed.review_round, 1);
    assert_eq!(reviewed.gate_failures, 0);
}

#[test]
fn gate_failures_are_consecutive_and_a_passing_gate_resets_them() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();
    let _ = t.submit_work_package(wp.id, "首次提交").unwrap();
    let failed = t.record_gate_failure(wp.id, "一次失败").unwrap();
    assert_eq!(failed.gate_failures, 1);
    let _ = t.submit_work_package(wp.id, "再次提交").unwrap();
    let passed = t.record_gate_passed(wp.id, "通过").unwrap();
    assert_eq!(passed.gate_failures, 0);
    assert_eq!(passed.review_round, 1);
    let _ = t.review_reject(wp.id, "补充实现").unwrap();
    let current = t.get_work_package(wp.id).unwrap();
    assert_eq!(current.status, WorkPackageStatus::InDev);
    assert_eq!(current.review_round, 2);

    let _ = t.submit_work_package(wp.id, "第二轮提交").unwrap();
    let failed = t.record_gate_failure(wp.id, "一次失败").unwrap();
    assert_eq!(failed.status, WorkPackageStatus::InDev);
    assert_eq!(failed.gate_failures, 1);
    assert_eq!(failed.review_round, 2);
    let _ = t.submit_work_package(wp.id, "第二轮再次提交").unwrap();
    let passed = t.record_gate_passed(wp.id, "通过").unwrap();
    assert_eq!(passed.gate_failures, 0);
    assert_eq!(passed.review_round, 2);
}

#[test]
fn review_rejections_block_on_third_round_and_owner_reset_restarts_rounds() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();

    for round in 1..=3_u32 {
        let current = t.get_work_package(wp.id).unwrap();
        assert_eq!(current.status, WorkPackageStatus::InDev);
        // Before the first gate pass there is no review round yet; each
        // rejection already advances to the next round while returning to dev.
        let expected_pending_round = if round == 1 { 0 } else { round };
        assert_eq!(current.review_round, expected_pending_round);
        let _ = t
            .submit_work_package(wp.id, &format!("第 {round} 轮提交"))
            .expect("submit round");
        let in_review = t.record_gate_passed(wp.id, "门禁通过").expect("gate pass");
        assert_eq!(in_review.status, WorkPackageStatus::InReview);
        assert_eq!(in_review.review_round, round);
        assert_eq!(in_review.gate_failures, 0);
        let rejected = t
            .review_reject(wp.id, &format!("第 {round} 次审阅打回"))
            .expect("reject round");
        if round < 3 {
            assert_eq!(rejected.status, WorkPackageStatus::InDev);
            assert_eq!(rejected.review_round, round + 1);
            assert!(t.open_decision_for_work_package(wp.id).unwrap().is_none());
        } else {
            assert_eq!(rejected.status, WorkPackageStatus::BlockedOnHuman);
            assert_eq!(rejected.blocked_from, Some(WorkPackageStatus::InReview));
            assert_eq!(rejected.review_round, 3);
            assert_eq!(rejected.gate_failures, 0);
        }
    }

    let decision = t
        .open_decision_for_work_package(wp.id)
        .unwrap()
        .expect("review breaker decision");
    assert_eq!(decision.kind, DecisionKind::ReworkBreaker);
    assert!(decision.background.contains("审阅"));
    assert!(!decision.background.contains("Review rejected"));
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人允许重置轮次"),
        )
        .unwrap();
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
    assert_eq!(restored.review_round, 0);
    assert_eq!(restored.gate_failures, 0);
    assert_eq!(restored.conflict_retries, 0);

    let _ = t.submit_work_package(wp.id, "重置后提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "重置后门禁通过").unwrap();
    let _ = t.approve_review(wp.id, "审阅通过").unwrap();
    let done = t.complete_merge(wp.id).unwrap();
    assert_eq!(done.status, WorkPackageStatus::Done);
}

#[test]
fn second_merge_conflict_blocks_and_owner_reset_allows_completion() {
    // This legacy scenario asserts the fuse boundary for an explicit budget of
    // one retry; the raised default (max_conflict_retries=3) is covered by
    // tests/git_conflicts.rs and tests/upg01_decisions.rs.
    let mut t = TestHub::with_config(HubConfig {
        max_conflict_retries: 1,
        ..HubConfig::default()
    });
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();

    let _ = t.submit_work_package(wp.id, "首次提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
    let merging = t.approve_review(wp.id, "审阅通过").unwrap();
    assert_eq!(merging.status, WorkPackageStatus::Merging);
    let first = t.report_merge_conflict(wp.id, "集成分支首次冲突").unwrap();
    assert_eq!(first.status, WorkPackageStatus::InDev);
    assert_eq!(first.conflict_retries, 1);
    assert!(t.open_decision_for_work_package(wp.id).unwrap().is_none());

    let _ = t.submit_work_package(wp.id, "冲突自解后再次提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
    let _ = t.approve_review(wp.id, "审阅再次通过").unwrap();
    let second = t.report_merge_conflict(wp.id, "第二次仍然冲突").unwrap();
    assert_eq!(second.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(second.blocked_from, Some(WorkPackageStatus::Merging));
    assert_eq!(second.conflict_retries, 2);
    let decision = t
        .open_decision_for_work_package(wp.id)
        .unwrap()
        .expect("merge conflict decision");
    assert_eq!(decision.kind, DecisionKind::MergeConflict);
    assert!(decision.background.contains("冲突"));
    assert!(!decision.background.contains("Integration-branch"));
    assert!(!decision.options.is_empty());
    assert!(!decision.architect_advice.is_empty());

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("主人允许重置冲突计数"),
        )
        .unwrap();
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
    assert_eq!(restored.conflict_retries, 0);
    // A MERGE_CONFLICT reset only clears the conflict budget; the earlier
    // review round and gate history remain auditable.
    assert_eq!(restored.gate_failures, 0);
    assert_eq!(restored.review_round, 1);

    let _ = t.submit_work_package(wp.id, "第三次提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
    let _ = t.approve_review(wp.id, "审阅通过").unwrap();
    let done = t.complete_merge(wp.id).unwrap();
    assert_eq!(done.status, WorkPackageStatus::Done);
}

#[test]
fn execution_error_blocked_and_timeout_each_create_an_anomaly_decision() {
    let mut t = TestHub::new();
    for anomaly in [
        AnomalyKind::Error,
        AnomalyKind::Blocked,
        AnomalyKind::Timeout,
    ] {
        let (_initiative, package) = create_initiative_with_package(&mut t.hub);
        let wp = t.claim_work_package(package.id).expect("claim");
        let decision = t
            .report_execution_anomaly(
                wp.id,
                anomaly,
                &format!("执行端上报证据 {}", anomaly.as_str()),
            )
            .expect("anomaly decision");
        assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
        assert_eq!(decision.status, DecisionStatus::Open);
        assert!(decision.background.contains(anomaly.as_str()));
        assert!(!decision.options.is_empty());
        assert!(!decision.architect_advice.is_empty());
        let blocked = t.get_work_package(wp.id).unwrap();
        assert_eq!(blocked.status, WorkPackageStatus::BlockedOnHuman);
        assert_eq!(blocked.blocked_from, Some(WorkPackageStatus::InDev));
        assert_eq!(blocked.gate_failures, 0);
        assert_eq!(blocked.review_round, 0);
        assert_eq!(
            t.open_decision_for_work_package(wp.id)
                .unwrap()
                .map(|open| open.id),
            Some(decision.id)
        );

        if anomaly == AnomalyKind::Blocked {
            let error = t
                .resolve_decision(decision.id, ResolutionAction::Directive, Some("   "))
                .unwrap_err();
            assert!(matches!(error, HubError::CommentRequired { .. }));
            assert_eq!(
                t.get_decision(decision.id).unwrap().status,
                DecisionStatus::Open
            );
        }
        let (action, comment) = match anomaly {
            AnomalyKind::Error => (ResolutionAction::AcceptAdvice, Some("采纳建议")),
            AnomalyKind::Blocked => (ResolutionAction::Directive, Some("补充批示后继续")),
            AnomalyKind::Timeout => (
                ResolutionAction::ResetRetriesAndContinue,
                Some("重置重试并继续"),
            ),
        };
        let expected_kind = action.kind();
        let resolved = t
            .resolve_decision(decision.id, action, comment)
            .expect("resolve anomaly");
        assert_eq!(resolved.status, DecisionStatus::Resolved);
        assert_eq!(resolved.resolution_action, Some(expected_kind));
        let restored = t.get_work_package(wp.id).unwrap();
        assert_eq!(restored.status, WorkPackageStatus::InDev);
        assert_eq!(restored.blocked_from, None);
        assert_eq!(restored.gate_failures, 0);
        assert_eq!(restored.review_round, 0);
        assert_eq!(restored.conflict_retries, 0);
        assert!(t.open_decision_for_work_package(wp.id).unwrap().is_none());
    }
}

#[test]
fn stall_timeout_is_measured_from_heartbeat_and_timeout_escalates() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let claimed = t.claim_work_package(package.id).unwrap();
    let initial_heartbeat = claimed.last_heartbeat_at.expect("claim heartbeat");
    let timeout_ms = 25 * 60_000_i64;
    assert!(
        t.detect_stall(package.id, initial_heartbeat + timeout_ms)
            .unwrap()
            .is_none()
    );

    let heartbeat = t.record_heartbeat(package.id).unwrap();
    let latest_heartbeat = heartbeat.last_heartbeat_at.expect("recorded heartbeat");
    assert!(latest_heartbeat >= initial_heartbeat);
    assert!(
        t.detect_stall(package.id, latest_heartbeat + timeout_ms)
            .unwrap()
            .is_none()
    );
    let decision = t
        .detect_stall(package.id, latest_heartbeat + timeout_ms + 1)
        .expect("stall check")
        .expect("timed out package escalates");
    assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
    assert!(decision.background.contains("timeout"));
    assert!(!decision.options.is_empty());
    assert!(!decision.architect_advice.is_empty());
    let blocked = t.get_work_package(package.id).unwrap();
    assert_eq!(blocked.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(blocked.blocked_from, Some(WorkPackageStatus::InDev));
    assert_eq!(
        t.open_decision_for_work_package(package.id)
            .unwrap()
            .map(|open| open.id),
        Some(decision.id)
    );
    assert!(
        t.detect_stall(package.id, latest_heartbeat + 2 * timeout_ms)
            .unwrap()
            .is_none()
    );
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::AcceptAdvice,
            Some("恢复执行"),
        )
        .unwrap();
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    let restored = t.get_work_package(package.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
}

#[test]
fn high_risk_mark_blocks_until_owner_explicitly_releases_it() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();
    let decision = t
        .mark_high_risk(wp.id, "改动涉及权限边界")
        .expect("mark high risk");
    assert_eq!(decision.kind, DecisionKind::HighRisk);
    assert_eq!(decision.status, DecisionStatus::Open);
    assert!(decision.background.contains("High-risk"));
    let held = t.get_work_package(wp.id).unwrap();
    assert_eq!(held.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(held.blocked_from, Some(WorkPackageStatus::InDev));
    assert!(held.is_high_risk);
    assert!(!held.high_risk_released);

    let invalid = t
        .resolve_decision(
            decision.id,
            ResolutionAction::AcceptAdvice,
            Some("采纳建议不能代替高风险放行"),
        )
        .unwrap_err();
    assert!(matches!(invalid, HubError::ResolutionNotAllowed { .. }));
    assert_eq!(
        t.get_work_package(wp.id).unwrap().status,
        WorkPackageStatus::BlockedOnHuman
    );

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::ApproveHighRisk,
            Some("主人明确放行高风险变更"),
        )
        .expect("owner releases risk");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::ApproveHighRisk)
    );
    let released = t.get_work_package(wp.id).unwrap();
    assert_eq!(released.status, WorkPackageStatus::InDev);
    assert_eq!(released.blocked_from, None);
    assert!(released.is_high_risk);
    assert!(released.high_risk_released);

    let _ = t.submit_work_package(wp.id, "提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
    let merging = t.approve_review(wp.id, "审阅通过").unwrap();
    assert_eq!(merging.status, WorkPackageStatus::Merging);
    let done = t.complete_merge(wp.id).unwrap();
    assert_eq!(done.status, WorkPackageStatus::Done);
}

#[test]
fn high_risk_flag_at_creation_holds_review_approval_until_released() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# 高风险标记");
    let mut request = NewWorkPackage::new("创建时标记高风险");
    request.is_high_risk = true;
    let package = t
        .create_work_packages(initiative.id, vec![request])
        .unwrap()
        .remove(0);
    let wp = t.claim_work_package(package.id).unwrap();
    let _ = t.submit_work_package(wp.id, "提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过").unwrap();
    let held = t.approve_review(wp.id, "审阅通过但需主人放行风险").unwrap();
    assert_eq!(held.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(held.blocked_from, Some(WorkPackageStatus::InReview));
    assert!(held.is_high_risk);
    assert!(!held.high_risk_released);
    let decision = t
        .open_decision_for_work_package(wp.id)
        .unwrap()
        .expect("high-risk decision");
    assert_eq!(decision.kind, DecisionKind::HighRisk);

    let resolved = t
        .resolve_decision(decision.id, ResolutionAction::ApproveHighRisk, Some("放行"))
        .unwrap();
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    let restored = t.get_work_package(wp.id).unwrap();
    assert_eq!(restored.status, WorkPackageStatus::InReview);
    assert_eq!(restored.blocked_from, None);
    assert!(restored.high_risk_released);
    let merging = t.approve_review(wp.id, "再次审阅通过").unwrap();
    assert_eq!(merging.status, WorkPackageStatus::Merging);
    let done = t.complete_merge(wp.id).unwrap();
    assert_eq!(done.status, WorkPackageStatus::Done);
}

#[test]
fn owner_cancel_work_package_releases_slot_but_does_not_unlock_dependents() {
    let config = HubConfig {
        max_concurrency: 1,
        ..HubConfig::default()
    };
    let mut t = TestHub::with_config(config);
    let initiative = create_locked_initiative(&mut t.hub, "# 主人取消工作包");
    let mut dependent = NewWorkPackage::coded("CANCEL-B", "依赖取消包的下游");
    dependent.depends_on = vec!["CANCEL-A".into()];
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::coded("CANCEL-A", "将被取消的工作包"),
                dependent,
                NewWorkPackage::coded("CANCEL-D", "独立工作包"),
            ],
        )
        .unwrap();
    let a = &packages[0];
    let b = &packages[1];
    let d = &packages[2];
    assert_eq!(a.status, WorkPackageStatus::ReadyForDev);
    assert_eq!(b.status, WorkPackageStatus::BlockedByDep);
    assert_eq!(d.status, WorkPackageStatus::ReadyForDev);
    let _ = t.claim_work_package(a.id).unwrap();
    assert!(matches!(
        t.claim_work_package(d.id),
        Err(HubError::ConcurrencyLimitReached { limit: 1, .. })
    ));
    let decision = t
        .report_execution_anomaly(a.id, AnomalyKind::Error, "外部依赖不可用")
        .unwrap();
    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::CancelWorkPackage,
            Some("主人决定取消该工作包"),
        )
        .unwrap();
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::CancelWorkPackage)
    );
    let cancelled = t.get_work_package(a.id).unwrap();
    assert_eq!(cancelled.status, WorkPackageStatus::Cancelled);
    assert_eq!(cancelled.blocked_from, None);
    assert_eq!(cancelled.paused_from, None);
    assert!(t.open_decision_for_work_package(a.id).unwrap().is_none());
    assert_eq!(
        t.get_work_package(b.id).unwrap().status,
        WorkPackageStatus::BlockedByDep,
        "a cancelled prerequisite is not DONE and must not unlock downstream"
    );
    let claimed = t
        .claim_work_package(d.id)
        .expect("cancelled package releases its slot");
    assert_eq!(claimed.status, WorkPackageStatus::InDev);
}
