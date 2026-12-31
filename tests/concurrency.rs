mod common;

use agent_hub::*;
use common::*;

#[test]
fn max_concurrency_blocks_extra_claims_and_done_releases_a_slot() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# 并发上限");
    let codes = ["CONC-A", "CONC-B", "CONC-C", "CONC-D"];
    let packages: Vec<NewWorkPackage> = codes
        .iter()
        .map(|code| NewWorkPackage::coded(*code, format!("工作包含 {code}")))
        .collect();
    let packages = t
        .create_work_packages(initiative.id, packages)
        .expect("create four ready packages");
    assert_eq!(initiative.max_concurrency, 3);
    for package in &packages {
        assert_eq!(package.status, WorkPackageStatus::ReadyForDev);
    }

    for package in &packages[..3] {
        let claimed = t
            .claim_work_package(package.id)
            .expect("claim within limit");
        assert_eq!(claimed.status, WorkPackageStatus::InDev);
    }
    let error = t
        .claim_work_package(packages[3].id)
        .expect_err("fourth claim must be blocked");
    assert!(matches!(
        error,
        HubError::ConcurrencyLimitReached {
            initiative_id,
            limit: 3,
        } if initiative_id == initiative.id
    ));
    assert_eq!(
        t.get_work_package(packages[3].id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );

    let first = packages[0].id;
    let _ = t.submit_work_package(first, "提交").expect("submit");
    let _ = t
        .record_gate_passed(first, "门禁通过")
        .expect("gate passed");
    let _ = t.approve_review(first, "审阅通过").expect("approved");
    let done = t.complete_merge(first).expect("merge done");
    assert_eq!(done.status, WorkPackageStatus::Done);

    let backfill = t
        .claim_work_package(packages[3].id)
        .expect("released slot is backfilled");
    assert_eq!(backfill.status, WorkPackageStatus::InDev);
}

#[test]
fn per_initiative_limit_overrides_the_config_default() {
    let mut t = TestHub::new();
    let mut request = initiative_request();
    request.max_concurrency = Some(1);
    let initiative = t.create_initiative(request).expect("create initiative");
    let initiative = t.lock_blueprint(initiative.id).expect("lock blueprint");
    assert_eq!(initiative.max_concurrency, 1);
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::coded("ONE-A", "工作包 A"),
                NewWorkPackage::coded("ONE-B", "工作包 B"),
            ],
        )
        .expect("create packages");
    let _ = t.claim_work_package(packages[0].id).expect("claim first");
    let error = t
        .claim_work_package(packages[1].id)
        .expect_err("second exceeds initiative override");
    assert!(matches!(
        error,
        HubError::ConcurrencyLimitReached { limit: 1, .. }
    ));
}

#[test]
fn paused_package_keeps_its_reserved_slot_until_resumed_and_completed() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# 暂停保留槽位");
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::coded("SLOT-A", "工作包 A"),
                NewWorkPackage::coded("SLOT-B", "工作包 B"),
                NewWorkPackage::coded("SLOT-C", "工作包 C"),
                NewWorkPackage::coded("SLOT-D", "工作包 D"),
            ],
        )
        .expect("create packages");
    for package in &packages[..3] {
        let _ = t.claim_work_package(package.id).expect("claim");
    }
    let paused = t.pause_work_package(packages[0].id).expect("pause first");
    assert_eq!(paused.status, WorkPackageStatus::Paused);
    assert_eq!(paused.paused_from, Some(WorkPackageStatus::InDev));
    assert!(matches!(
        t.claim_work_package(packages[3].id),
        Err(HubError::ConcurrencyLimitReached { limit: 3, .. })
    ));
    let resumed = t.resume_work_package(packages[0].id).expect("resume first");
    assert_eq!(resumed.status, WorkPackageStatus::InDev);
    let _ = t.submit_work_package(packages[0].id, "提交").unwrap();
    let _ = t.record_gate_passed(packages[0].id, "通过").unwrap();
    let _ = t.approve_review(packages[0].id, "通过").unwrap();
    let _ = t.complete_merge(packages[0].id).unwrap();
    let backfilled = t
        .claim_work_package(packages[3].id)
        .expect("slot released after done");
    assert_eq!(backfilled.status, WorkPackageStatus::InDev);
}

#[test]
fn update_max_concurrency_adjusts_runtime_ceiling_and_validates_state() {
    let mut t = TestHub::new();
    let mut request = initiative_request();
    request.max_concurrency = Some(1);
    let initiative = t.create_initiative(request).expect("create initiative");
    let initiative = t.lock_blueprint(initiative.id).expect("lock blueprint");
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::coded("DYN-A", "工作包 A"),
                NewWorkPackage::coded("DYN-B", "工作包 B"),
                NewWorkPackage::coded("DYN-C", "工作包 C"),
            ],
        )
        .expect("create packages");

    let _ = t.claim_work_package(packages[0].id).expect("claim first");
    assert!(matches!(
        t.claim_work_package(packages[1].id),
        Err(HubError::ConcurrencyLimitReached { limit: 1, .. })
    ));

    // Reject zero.
    assert!(matches!(
        t.hub.update_max_concurrency(initiative.id, 0),
        Err(HubError::Validation(_))
    ));

    // Raise 1 -> 2 unblocks claiming the second package and emits an event.
    let raised = t
        .hub
        .update_max_concurrency(initiative.id, 2)
        .expect("raise concurrency");
    assert_eq!(raised.max_concurrency, 2);
    let events = t
        .hub
        .list_timeline_events(initiative.id)
        .expect("initiative timeline");
    let update_events: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == TimelineEventType::InitiativeConcurrencyUpdated)
        .collect();
    assert_eq!(update_events.len(), 1);
    assert_eq!(update_events[0].payload["from"], 1);
    assert_eq!(update_events[0].payload["to"], 2);

    // Same value is a no-op (no duplicate event).
    let noop = t
        .hub
        .update_max_concurrency(initiative.id, 2)
        .expect("noop concurrency update");
    assert_eq!(noop.max_concurrency, 2);
    assert_eq!(
        t.hub
            .list_timeline_events(initiative.id)
            .unwrap()
            .iter()
            .filter(|e| e.event_type == TimelineEventType::InitiativeConcurrencyUpdated)
            .count(),
        1
    );

    let _ = t
        .claim_work_package(packages[1].id)
        .expect("claim second after raising limit");

    // Soft lowering below occupied slots keeps running packages active and blocks new claims.
    let lowered = t
        .hub
        .update_max_concurrency(initiative.id, 1)
        .expect("lower below occupied");
    assert_eq!(lowered.max_concurrency, 1);
    assert_eq!(
        t.get_work_package(packages[0].id).unwrap().status,
        WorkPackageStatus::InDev
    );
    assert_eq!(
        t.get_work_package(packages[1].id).unwrap().status,
        WorkPackageStatus::InDev
    );
    assert!(matches!(
        t.claim_work_package(packages[2].id),
        Err(HubError::ConcurrencyLimitReached { limit: 1, .. })
    ));

    // Allowed while PAUSED.
    let _ = t.hub.pause_initiative(initiative.id).expect("pause");
    let while_paused = t
        .hub
        .update_max_concurrency(initiative.id, 4)
        .expect("update while paused");
    assert_eq!(while_paused.max_concurrency, 4);
    assert_eq!(while_paused.status, InitiativeStatus::Paused);

    // Rejected when CANCELLED.
    let _ = t.hub.cancel_initiative(initiative.id).expect("cancel");
    assert!(matches!(
        t.hub.update_max_concurrency(initiative.id, 2),
        Err(HubError::Validation(_))
    ));

    // Rejected when COMPLETED.
    let mut done_init = create_locked_initiative(&mut t.hub, "# 已完成");
    done_init = t
        .hub
        .complete_initiative(done_init.id)
        .expect("complete empty initiative");
    assert!(matches!(
        t.hub.update_max_concurrency(done_init.id, 2),
        Err(HubError::Validation(_))
    ));
}
