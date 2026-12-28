mod common;

use agent_hub::*;
use common::*;

#[test]
fn normal_flow_reaches_done_and_rejects_illegal_transitions() {
    let mut t = TestHub::new();
    let initiative = t
        .create_initiative(initiative_request())
        .expect("create initiative");
    let wp = t
        .create_work_packages(initiative.id, vec![NewWorkPackage::new("正常流转")])
        .expect("create package")
        .remove(0);
    assert_eq!(wp.status, WorkPackageStatus::Draft);
    assert_eq!(wp.review_round, 0);
    assert!(matches!(
        t.claim_work_package(wp.id),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::Draft,
            to: WorkPackageStatus::InDev,
            ..
        })
    ));

    let locked = t.lock_blueprint(initiative.id).expect("lock blueprint");
    assert!(locked.blueprint_locked);
    let wp = t.get_work_package(wp.id).expect("reload package");
    assert_eq!(wp.status, WorkPackageStatus::ReadyForDev);

    assert!(matches!(
        t.submit_work_package(wp.id, "过早提交"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::ReadyForDev,
            to: WorkPackageStatus::GateChecking,
            ..
        })
    ));
    assert!(matches!(
        t.approve_review(wp.id, "过早审阅"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::ReadyForDev,
            to: WorkPackageStatus::Merging,
            ..
        })
    ));
    assert!(matches!(
        t.complete_merge(wp.id),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::ReadyForDev,
            to: WorkPackageStatus::Done,
            ..
        })
    ));

    let wp = t.claim_work_package(wp.id).expect("claim");
    assert_eq!(wp.status, WorkPackageStatus::InDev);
    assert!(wp.last_heartbeat_at.is_some());
    assert!(matches!(
        t.claim_work_package(wp.id),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::InDev,
            ..
        })
    ));
    assert!(matches!(
        t.record_gate_passed(wp.id, "跳过提交"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::InDev,
            to: WorkPackageStatus::InReview,
            ..
        })
    ));

    let wp = t
        .submit_work_package(wp.id, "提交实现与证据")
        .expect("submit");
    assert_eq!(wp.status, WorkPackageStatus::GateChecking);
    assert!(matches!(
        t.submit_work_package(wp.id, "重复提交"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::GateChecking,
            ..
        })
    ));
    assert!(matches!(
        t.approve_review(wp.id, "跳过审阅入口"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::GateChecking,
            ..
        })
    ));

    let wp = t
        .record_gate_passed(wp.id, "机械门禁通过")
        .expect("gate passed");
    assert_eq!(wp.status, WorkPackageStatus::InReview);
    assert_eq!(wp.review_round, 1);
    assert_eq!(wp.gate_failures, 0);
    assert!(matches!(
        t.submit_work_package(wp.id, "审阅中重复提交"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::InReview,
            ..
        })
    ));
    assert!(matches!(
        t.record_gate_failure(wp.id, "审阅中重复门禁"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::InReview,
            ..
        })
    ));

    let wp = t.approve_review(wp.id, "审阅通过").expect("approve");
    assert_eq!(wp.status, WorkPackageStatus::Merging);
    assert!(matches!(
        t.approve_review(wp.id, "重复通过"),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::Merging,
            ..
        })
    ));

    let wp = t.complete_merge(wp.id).expect("merge done");
    assert_eq!(wp.status, WorkPackageStatus::Done);
    assert!(matches!(
        t.claim_work_package(wp.id),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::Done,
            ..
        })
    ));
    assert!(matches!(
        t.pause_work_package(wp.id),
        Err(HubError::PauseNotAllowed {
            status: WorkPackageStatus::Done,
            ..
        })
    ));

    let events = t
        .list_timeline_events(initiative.id)
        .expect("timeline events");
    assert!(events.windows(2).all(|pair| pair[0].id < pair[1].id));
    let types: Vec<_> = events.iter().map(|event| event.event_type).collect();
    for expected in [
        TimelineEventType::InitiativeCreated,
        TimelineEventType::WorkPackageCreated,
        TimelineEventType::BlueprintLocked,
        TimelineEventType::WorkPackageStateChanged,
        TimelineEventType::WorkPackageClaimed,
        TimelineEventType::SubmissionReceived,
        TimelineEventType::GatePassed,
        TimelineEventType::ReviewApproved,
        TimelineEventType::MergeSucceeded,
    ] {
        assert!(types.contains(&expected), "missing event {expected:?}");
    }
}
