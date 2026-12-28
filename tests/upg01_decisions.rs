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
    assert_eq!(event.payload["reset_counters"], json!(["gate_failures"]));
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
    assert_eq!(event.payload["reset_counters"], json!(["review_round"]));
}

#[test]
fn merge_conflict_copy_is_chinese_and_reset_clears_only_conflict_budget() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    let _ = t.submit_work_package(wp.id, "首次提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "首次门禁").unwrap();
    let merging = t.approve_review(wp.id, "首次审阅").unwrap();
    assert_eq!(merging.status, WorkPackageStatus::Merging);
    let first = t.report_merge_conflict(wp.id, "第一次冲突").unwrap();
    assert_eq!(first.status, WorkPackageStatus::InDev);
    assert_eq!(first.conflict_retries, 1);
    let _ = t.submit_work_package(wp.id, "冲突自解后提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "再次门禁通过").unwrap();
    let _ = t.approve_review(wp.id, "再次审阅通过").unwrap();
    let second = t.report_merge_conflict(wp.id, "同一文件重复冲突").unwrap();
    assert_eq!(second.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(second.blocked_from, Some(WorkPackageStatus::Merging));
    let decision = t.open_decision_for_work_package(wp.id).unwrap().unwrap();
    assert_eq!(decision.kind, DecisionKind::MergeConflict);
    assert_eq!(
        decision.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert_eq!(
        decision.background,
        "合入集成分支时冲突持续存在，已尝试 2 次（max_conflict_retries=1）。最新证据：同一文件重复冲突"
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
    assert_eq!(event.payload["reset_counters"], json!(["conflict_retries"]));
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
    // Anomalies are blocked from IN_DEV, which belongs to the review-round
    // budget per the resolution reset matrix. Gate and conflict histories are
    // not collateral damage.
    assert_eq!(restored.review_round, 0);
    assert_eq!(restored.gate_failures, 7);
    assert_eq!(restored.conflict_retries, 4);
    let event = resolved_event(&t, wp.id, decision.id);
    assert_eq!(event.payload["reset_counters"], json!(["review_round"]));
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
