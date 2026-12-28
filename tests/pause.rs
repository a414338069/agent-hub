mod common;

use std::time::Duration;

use agent_hub::*;
use common::*;

fn assert_package_state_restored(before: &[WorkPackage], after: &[WorkPackage]) {
    assert_eq!(before.len(), after.len());
    for (before, after) in before.iter().zip(after) {
        assert_eq!(after.id, before.id);
        assert_eq!(after.status, before.status);
        assert_eq!(after.paused_from, before.paused_from);
        assert_eq!(after.blocked_from, before.blocked_from);
        assert_eq!(after.review_round, before.review_round);
        assert_eq!(after.gate_failures, before.gate_failures);
        assert_eq!(after.conflict_retries, before.conflict_retries);
        assert_eq!(after.is_high_risk, before.is_high_risk);
        assert_eq!(after.high_risk_released, before.high_risk_released);
    }
}

#[test]
fn single_package_pause_freezes_all_progression_and_restores_exact_state() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);

    let paused = t.pause_work_package(package.id).expect("pause ready");
    assert_eq!(paused.status, WorkPackageStatus::Paused);
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::ReadyForDev));
    assert!(matches!(
        t.claim_work_package(package.id),
        Err(HubError::WorkPackagePaused { .. })
    ));
    let paused_again = t
        .pause_work_package(package.id)
        .expect("pause is idempotent");
    assert_eq!(
        paused_again.paused_from,
        Some(WorkPackageStatus::ReadyForDev)
    );
    let resumed = t.resume_work_package(package.id).expect("resume ready");
    assert_eq!(resumed.status, WorkPackageStatus::ReadyForDev);
    assert_eq!(resumed.paused_from, None);

    let claimed = t.claim_work_package(package.id).expect("claim");
    assert_eq!(claimed.status, WorkPackageStatus::InDev);
    let paused = t.pause_work_package(package.id).expect("pause in dev");
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::InDev));
    assert!(matches!(
        t.submit_work_package(package.id, "暂停中提交"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.record_gate_failure(package.id, "暂停中门禁"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.record_gate_passed(package.id, "暂停中门禁"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.approve_review(package.id, "暂停中审阅"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.complete_merge(package.id),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.report_execution_anomaly(package.id, AnomalyKind::Error, "暂停中异常"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.record_heartbeat(package.id),
        Err(HubError::WorkPackagePaused { .. })
    ));
    let still = t.get_work_package(package.id).unwrap();
    assert_eq!(still.status, WorkPackageStatus::Paused);
    assert_eq!(still.paused_from, Some(WorkPackageStatus::InDev));
    assert!(!still.is_high_risk);
    assert_eq!(still.gate_failures, 0);
    assert_eq!(still.review_round, 0);
    let resumed = t.resume_work_package(package.id).expect("resume in dev");
    assert_eq!(resumed.status, WorkPackageStatus::InDev);
    assert_eq!(resumed.paused_from, None);

    let _ = t
        .submit_work_package(package.id, "提交交工单")
        .expect("submit");
    let paused = t
        .pause_work_package(package.id)
        .expect("pause in gate checking");
    assert_eq!(paused.status, WorkPackageStatus::Paused);
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::GateChecking));
    assert!(matches!(
        t.record_gate_passed(package.id, "暂停中通过"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    let resumed = t
        .resume_work_package(package.id)
        .expect("resume in gate checking");
    assert_eq!(resumed.status, WorkPackageStatus::GateChecking);
    assert_eq!(resumed.paused_from, None);

    let _ = t
        .record_gate_passed(package.id, "门禁通过")
        .expect("gate pass");
    let paused = t.pause_work_package(package.id).expect("pause in review");
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::InReview));
    assert!(matches!(
        t.review_reject(package.id, "暂停中打回"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    assert!(matches!(
        t.approve_review(package.id, "暂停中通过"),
        Err(HubError::WorkPackagePaused { .. })
    ));
    let resumed = t.resume_work_package(package.id).expect("resume in review");
    assert_eq!(resumed.status, WorkPackageStatus::InReview);
    assert_eq!(resumed.review_round, 1);
    assert_eq!(resumed.gate_failures, 0);
    assert_eq!(resumed.blocked_from, None);
    assert!(
        t.open_decision_for_work_package(package.id)
            .unwrap()
            .is_none()
    );
    let _ = t
        .approve_review(package.id, "审阅通过")
        .expect("review after resume");
}

#[test]
fn global_pause_freezes_claims_and_progression_then_restores_package_snapshots() {
    let mut t = TestHub::new();
    let initiative_a = create_locked_initiative(&mut t.hub, "# 全局急停 A");
    let packages_a = t
        .create_work_packages(
            initiative_a.id,
            vec![
                NewWorkPackage::coded("GLOBAL-A1", "工作包 A1"),
                NewWorkPackage::coded("GLOBAL-A2", "工作包 A2"),
            ],
        )
        .expect("packages A");
    let initiative_b = create_locked_initiative(&mut t.hub, "# 全局急停 B");
    let packages_b = t
        .create_work_packages(initiative_b.id, vec![NewWorkPackage::new("工作包 B1")])
        .expect("packages B");
    let a1 = t.claim_work_package(packages_a[0].id).expect("claim A1");
    let b1 = t.claim_work_package(packages_b[0].id).expect("claim B1");
    assert_eq!(a1.status, WorkPackageStatus::InDev);
    assert_eq!(b1.status, WorkPackageStatus::InDev);

    let global_pause = t.pause_all().expect("global pause");
    assert_eq!(global_pause.len(), 2);
    assert!(
        global_pause
            .iter()
            .all(|initiative| initiative.status == InitiativeStatus::Paused)
    );
    assert!(t.pause_all().expect("idempotent pause").is_empty());
    let snapshot_a = t.list_work_packages(initiative_a.id).unwrap();
    let snapshot_b = t.list_work_packages(initiative_b.id).unwrap();
    assert_eq!(
        snapshot_a[0].status,
        WorkPackageStatus::InDev,
        "global pause must not rewrite package status"
    );

    assert!(matches!(
        t.claim_work_package(packages_a[1].id),
        Err(HubError::InitiativePaused { initiative_id }) if initiative_id == initiative_a.id
    ));
    assert!(matches!(
        t.submit_work_package(a1.id, "全局暂停中提交"),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.record_gate_failure(a1.id, "全局暂停中门禁"),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.record_gate_passed(a1.id, "全局暂停中门禁"),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.approve_review(a1.id, "全局暂停中审阅"),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.complete_merge(b1.id),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.record_heartbeat(b1.id),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.report_execution_anomaly(b1.id, AnomalyKind::Error, "全局暂停中异常"),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.register_session(b1.id, "dsh", "paused-session", Seat::Lead, 0),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.save_handoff(b1.id, handoff_from("paused-session", "全局暂停中保存")),
        Err(HubError::InitiativePaused { .. })
    ));
    assert!(matches!(
        t.create_initiative(initiative_request()),
        Err(HubError::GloballyPaused)
    ));
    assert_eq!(
        t.list_work_packages(initiative_a.id).unwrap(),
        snapshot_a,
        "failed writes during global pause must not mutate packages"
    );
    assert_eq!(t.list_work_packages(initiative_b.id).unwrap(), snapshot_b);

    let global_resume = t.resume_all().expect("global resume");
    assert_eq!(global_resume.len(), 2);
    assert!(
        global_resume
            .iter()
            .all(|initiative| initiative.status == InitiativeStatus::Active)
    );
    assert!(t.resume_all().expect("idempotent resume").is_empty());
    let resumed_a = t.list_work_packages(initiative_a.id).unwrap();
    let resumed_b = t.list_work_packages(initiative_b.id).unwrap();
    assert_package_state_restored(&snapshot_a, &resumed_a);
    assert_package_state_restored(&snapshot_b, &resumed_b);
    assert!(
        resumed_a[0].last_heartbeat_at >= snapshot_a[0].last_heartbeat_at,
        "global resume refreshes IN_DEV heartbeats"
    );
    assert!(
        t.claim_work_package(packages_a[1].id).is_ok(),
        "claims work again after global resume"
    );
    assert!(
        t.submit_work_package(a1.id, "恢复后提交").is_ok(),
        "progression works again after global resume"
    );
}

#[test]
fn global_pause_blocks_new_initiatives_even_with_zero_packages() {
    let mut t = TestHub::new();
    assert!(t.pause_all().expect("global pause").is_empty());
    assert!(matches!(
        t.create_initiative(initiative_request()),
        Err(HubError::GloballyPaused)
    ));
    assert!(t.resume_all().expect("global resume").is_empty());
    let initiative = t
        .create_initiative(initiative_request())
        .expect("new initiative allowed after global resume");
    assert_eq!(initiative.status, InitiativeStatus::Active);
}

#[test]
fn global_pause_time_is_not_counted_as_stall_after_resume() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let claimed = t.claim_work_package(package.id).unwrap();
    let old_heartbeat = claimed.last_heartbeat_at.unwrap();
    let timeout_ms = 25 * 60_000_i64;

    assert_eq!(t.pause_all().expect("global pause").len(), 1);
    assert!(
        t.detect_stall(package.id, old_heartbeat + timeout_ms + 1)
            .unwrap()
            .is_none(),
        "stall detection stays frozen during global pause"
    );
    // Ensure the refresh timestamp is measurably later than the pre-pause
    // heartbeat, so the old-heartbeat anchor below is deterministic.
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(t.resume_all().expect("global resume").len(), 1);
    let resumed = t.get_work_package(package.id).unwrap();
    assert_eq!(resumed.status, WorkPackageStatus::InDev);
    let refreshed_heartbeat = resumed.last_heartbeat_at.unwrap();
    assert!(
        refreshed_heartbeat > old_heartbeat,
        "resume must refresh the heartbeat after the pause interval"
    );
    assert!(
        t.detect_stall(package.id, old_heartbeat + timeout_ms + 1)
            .unwrap()
            .is_none(),
        "time spent globally paused must not trigger an immediate timeout"
    );
    assert!(
        t.detect_stall(package.id, refreshed_heartbeat + timeout_ms)
            .unwrap()
            .is_none(),
        "the timeout boundary is anchored to the refreshed heartbeat"
    );
    let decision = t
        .detect_stall(package.id, refreshed_heartbeat + timeout_ms + 1)
        .unwrap()
        .expect("real post-resume idle time still escalates");
    assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
}

#[test]
fn global_resume_preserves_independently_paused_package_until_its_own_resume() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let paused = t.pause_work_package(package.id).expect("independent pause");
    assert_eq!(paused.status, WorkPackageStatus::Paused);
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::ReadyForDev));

    assert_eq!(t.pause_all().expect("global pause").len(), 1);
    assert!(matches!(
        t.resume_work_package(package.id),
        Err(HubError::InitiativePaused { .. })
    ));
    assert_eq!(t.resume_all().expect("global resume").len(), 1);
    let still_paused = t.get_work_package(package.id).unwrap();
    assert_eq!(still_paused.status, WorkPackageStatus::Paused);
    assert_eq!(
        still_paused.paused_from,
        Some(WorkPackageStatus::ReadyForDev)
    );

    let restored = t
        .resume_work_package(package.id)
        .expect("own resume restores independently paused package");
    assert_eq!(restored.status, WorkPackageStatus::ReadyForDev);
    assert_eq!(restored.paused_from, None);
    assert!(t.claim_work_package(package.id).is_ok());
}

#[test]
fn initiative_pause_freezes_only_its_nonterminal_packages_and_restores_exactly() {
    let config = HubConfig {
        max_concurrency: 20,
        ..HubConfig::default()
    };
    let mut t = TestHub::with_config(config);
    let initiative = create_locked_initiative(&mut t.hub, "# 单需求急停状态还原");
    let mut blocked_by_dep = NewWorkPackage::coded("INIT-DEP", "等待 READY 完成");
    blocked_by_dep.depends_on = vec!["INIT-READY".into()];
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::coded("INIT-READY", "保持就绪"),
                blocked_by_dep,
                NewWorkPackage::coded("INIT-INDEP", "之前已独立暂停"),
                NewWorkPackage::coded("INIT-DONE", "已经完成"),
                NewWorkPackage::coded("INIT-CANCEL", "已经取消"),
                NewWorkPackage::coded("INIT-DEV", "开发中"),
                NewWorkPackage::coded("INIT-GATE", "门禁检查中"),
                NewWorkPackage::coded("INIT-REVIEW", "审阅中"),
                NewWorkPackage::coded("INIT-MERGE", "合入中"),
                NewWorkPackage::coded("INIT-HUMAN", "等待人工裁决"),
            ],
        )
        .unwrap();
    assert_eq!(packages.len(), 10);
    assert_eq!(packages[0].status, WorkPackageStatus::ReadyForDev);
    assert_eq!(packages[1].status, WorkPackageStatus::BlockedByDep);

    // Independently paused before the initiative-wide emergency stop.
    let independent = t.pause_work_package(packages[2].id).unwrap();
    assert_eq!(independent.status, WorkPackageStatus::Paused);
    assert_eq!(
        independent.paused_from,
        Some(WorkPackageStatus::ReadyForDev)
    );

    // DONE goes through the full domain lifecycle (real Git is not needed).
    let _ = t.claim_work_package(packages[3].id).unwrap();
    let _ = t.submit_work_package(packages[3].id, "完成包提交").unwrap();
    let _ = t.record_gate_passed(packages[3].id, "门禁通过").unwrap();
    let _ = t.approve_review(packages[3].id, "审阅通过").unwrap();
    let done = t.complete_merge(packages[3].id).unwrap();
    assert_eq!(done.status, WorkPackageStatus::Done);

    // CANCELLED is the other terminal state that pause must not touch.
    let _ = t.claim_work_package(packages[4].id).unwrap();
    let cancellation = t
        .report_execution_anomaly(packages[4].id, AnomalyKind::Error, "准备取消")
        .unwrap();
    let _ = t
        .resolve_decision(
            cancellation.id,
            ResolutionAction::CancelWorkPackage,
            Some("取消工作包"),
        )
        .unwrap();

    let _ = t.claim_work_package(packages[5].id).unwrap();
    let _ = t.claim_work_package(packages[6].id).unwrap();
    let _ = t.submit_work_package(packages[6].id, "停在门禁").unwrap();
    let _ = t.claim_work_package(packages[7].id).unwrap();
    let _ = t.submit_work_package(packages[7].id, "停在审阅前").unwrap();
    let _ = t.record_gate_passed(packages[7].id, "停在审阅").unwrap();
    let _ = t.claim_work_package(packages[8].id).unwrap();
    let _ = t.submit_work_package(packages[8].id, "停在合入前").unwrap();
    let _ = t
        .record_gate_passed(packages[8].id, "停在合入门禁")
        .unwrap();
    let _ = t.approve_review(packages[8].id, "停在合入").unwrap();
    let _ = t.claim_work_package(packages[9].id).unwrap();
    let open_anomaly = t
        .report_execution_anomaly(packages[9].id, AnomalyKind::Blocked, "等待人工")
        .unwrap();

    let other_initiative = create_locked_initiative(&mut t.hub, "# 另一个不受影响的需求单");
    let other_package = t
        .create_work_packages(
            other_initiative.id,
            vec![NewWorkPackage::coded("OTHER-READY", "其他需求单的工作包")],
        )
        .unwrap()
        .remove(0);

    let before: Vec<WorkPackage> = t.list_work_packages(initiative.id).unwrap();
    let expected_before = [
        WorkPackageStatus::ReadyForDev,
        WorkPackageStatus::BlockedByDep,
        WorkPackageStatus::Paused,
        WorkPackageStatus::Done,
        WorkPackageStatus::Cancelled,
        WorkPackageStatus::InDev,
        WorkPackageStatus::GateChecking,
        WorkPackageStatus::InReview,
        WorkPackageStatus::Merging,
        WorkPackageStatus::BlockedOnHuman,
    ];
    assert_eq!(
        before.iter().map(|p| p.status).collect::<Vec<_>>(),
        expected_before
    );

    let paused = t.pause_initiative(initiative.id).expect("pause initiative");
    assert_eq!(paused.status, InitiativeStatus::Paused);
    assert_eq!(paused.id, initiative.id);
    let paused_again = t.pause_initiative(initiative.id).expect("idempotent pause");
    assert_eq!(paused_again.status, InitiativeStatus::Paused);
    assert_eq!(paused_again.updated_at, paused.updated_at);

    for original in &before {
        let current = t.get_work_package(original.id).unwrap();
        match original.status {
            WorkPackageStatus::Done | WorkPackageStatus::Cancelled | WorkPackageStatus::Paused => {
                assert_eq!(current.status, original.status, "{}", original.code);
                assert_eq!(
                    current.paused_from, original.paused_from,
                    "{}",
                    original.code
                );
                assert_eq!(
                    current.updated_at, original.updated_at,
                    "terminal or independently paused package must not be rewritten: {}",
                    original.code
                );
            }
            nonterminal => {
                assert_eq!(
                    current.status,
                    WorkPackageStatus::Paused,
                    "{}",
                    original.code
                );
                assert_eq!(
                    current.paused_from,
                    Some(nonterminal),
                    "paused_from must retain prior stage for {}",
                    original.code
                );
            }
        }
        assert_eq!(
            current.blocked_from, original.blocked_from,
            "{}",
            original.code
        );
        assert_eq!(
            current.review_round, original.review_round,
            "{}",
            original.code
        );
        assert_eq!(
            current.gate_failures, original.gate_failures,
            "{}",
            original.code
        );
        assert_eq!(
            current.conflict_retries, original.conflict_retries,
            "{}",
            original.code
        );
    }
    assert!(matches!(
        t.record_heartbeat(packages[5].id),
        Err(HubError::InitiativePaused { initiative_id }) if initiative_id == initiative.id
    ));
    let other_initiative_after = t.get_initiative(other_initiative.id).unwrap();
    assert_eq!(other_initiative_after.status, InitiativeStatus::Active);
    assert_eq!(
        t.get_work_package(other_package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );

    std::thread::sleep(Duration::from_millis(20));
    let resumed = t
        .resume_initiative(initiative.id)
        .expect("resume initiative");
    assert_eq!(resumed.status, InitiativeStatus::Active);
    let resumed_again = t
        .resume_initiative(initiative.id)
        .expect("idempotent resume");
    assert_eq!(resumed_again.status, InitiativeStatus::Active);
    assert_eq!(resumed_again.updated_at, resumed.updated_at);

    for original in &before {
        let current = t.get_work_package(original.id).unwrap();
        if original.status == WorkPackageStatus::Paused {
            // This pause predates the initiative-wide stop and survives it.
            assert_eq!(
                current.status,
                WorkPackageStatus::Paused,
                "{}",
                original.code
            );
            assert_eq!(
                current.paused_from, original.paused_from,
                "{}",
                original.code
            );
        } else {
            assert_eq!(current.status, original.status, "{}", original.code);
            assert_eq!(current.paused_from, None, "{}", original.code);
        }
        assert_eq!(
            current.blocked_from, original.blocked_from,
            "{}",
            original.code
        );
        assert_eq!(
            current.review_round, original.review_round,
            "{}",
            original.code
        );
        assert_eq!(
            current.gate_failures, original.gate_failures,
            "{}",
            original.code
        );
        assert_eq!(
            current.conflict_retries, original.conflict_retries,
            "{}",
            original.code
        );
        if original.status == WorkPackageStatus::InDev {
            assert!(
                current.last_heartbeat_at.unwrap() > original.last_heartbeat_at.unwrap(),
                "restoring IN_DEV must refresh the heartbeat"
            );
        }
    }

    // Restored packages can progress again; the unrelated initiative never moved.
    assert!(t.record_heartbeat(packages[5].id).is_ok());
    assert!(t.claim_work_package(packages[0].id).is_ok());
    let independent_restored = t.resume_work_package(packages[2].id).unwrap();
    assert_eq!(independent_restored.status, WorkPackageStatus::ReadyForDev);
    assert_eq!(independent_restored.paused_from, None);
    assert_eq!(
        t.open_decision_for_work_package(packages[9].id)
            .unwrap()
            .map(|decision| decision.id),
        Some(open_anomaly.id),
        "a restored BLOCKED_ON_HUMAN package keeps its open decision"
    );
    assert_eq!(
        t.get_work_package(other_package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );
}

#[test]
fn initiative_resume_cannot_bypass_the_global_emergency_pause() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# 全局急停优先");
    let package = t
        .create_work_packages(
            initiative.id,
            vec![NewWorkPackage::coded(
                "GLOBAL-WINS",
                "全局停止下不可单独恢复",
            )],
        )
        .unwrap()
        .remove(0);
    assert_eq!(t.pause_all().unwrap().len(), 1);
    assert!(matches!(
        t.resume_initiative(initiative.id),
        Err(HubError::GloballyPaused)
    ));
    assert_eq!(
        t.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Paused
    );
    assert_eq!(
        t.get_work_package(package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev,
        "global pause leaves package rows untouched"
    );
    assert_eq!(t.resume_all().unwrap().len(), 1);
    let already_active = t.resume_initiative(initiative.id).unwrap();
    assert_eq!(already_active.status, InitiativeStatus::Active);
    assert_eq!(
        t.get_work_package(package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );
}
