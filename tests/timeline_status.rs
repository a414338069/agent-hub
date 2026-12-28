mod common;

use agent_hub::*;
use common::*;

#[test]
fn timeline_after_query_and_status_summary_track_committed_state() {
    let mut t = TestHub::new();
    let initial = t.status_summary().expect("initial status");
    assert!(!initial.globally_paused);
    assert_eq!(initial.initiatives.total, 0);
    assert_eq!(initial.work_packages.total, 0);
    assert_eq!(initial.decisions.open, 0);
    assert_eq!(initial.latest_event_id, None);
    assert_eq!(initial.storage.journal_mode, "wal");
    assert!(initial.storage.foreign_keys);
    assert!(initial.storage.schema_version >= 2);

    let initiative = t.create_initiative(initiative_request()).unwrap();
    let _ = t.lock_blueprint(initiative.id).unwrap();
    let package = t
        .create_work_packages(
            initiative.id,
            vec![NewWorkPackage::new("timeline query target")],
        )
        .unwrap()
        .remove(0);

    let all = t.list_timeline_events_after(0).unwrap();
    let ids: Vec<i64> = all.iter().map(|event| event.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4]);
    assert!(all.windows(2).all(|pair| pair[0].id < pair[1].id));
    let after_two = t.list_timeline_events_after(2).unwrap();
    assert_eq!(
        after_two.iter().map(|event| event.id).collect::<Vec<_>>(),
        vec![3, 4]
    );
    assert!(t.list_timeline_events_after(4).unwrap().is_empty());
    assert!(matches!(
        t.list_timeline_events_after(-1),
        Err(HubError::Validation(_))
    ));

    let summary = t.status_summary().unwrap();
    assert!(!summary.globally_paused);
    assert_eq!(summary.initiatives.total, 1);
    assert_eq!(summary.initiatives.active, 1);
    assert_eq!(summary.initiatives.paused, 0);
    assert_eq!(summary.work_packages.total, 1);
    assert_eq!(
        summary.work_packages.by_status.get("READY_FOR_DEV"),
        Some(&1)
    );
    assert_eq!(summary.decisions.open, 0);
    assert_eq!(summary.latest_event_id, Some(4));

    let paused = t.pause_all().unwrap();
    assert_eq!(paused.len(), 1);
    let summary = t.status_summary().unwrap();
    assert!(summary.globally_paused);
    assert_eq!(summary.initiatives.active, 0);
    assert_eq!(summary.initiatives.paused, 1);
    assert_eq!(summary.latest_event_id, Some(5));
    assert_eq!(
        t.get_work_package(package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );

    let resumed = t.resume_all().unwrap();
    assert_eq!(resumed.len(), 1);
    let summary = t.status_summary().unwrap();
    assert!(!summary.globally_paused);
    assert_eq!(summary.initiatives.active, 1);
    assert_eq!(summary.initiatives.paused, 0);
    assert_eq!(summary.latest_event_id, Some(6));
}

#[test]
fn complete_initiative_requires_terminal_packages_and_cancel_resolves_open_decisions() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# completion blueprint");
    let package = t
        .create_work_packages(
            initiative.id,
            vec![NewWorkPackage::new("completion target")],
        )
        .unwrap()
        .remove(0);
    assert!(matches!(
        t.complete_initiative(initiative.id),
        Err(HubError::Validation(_))
    ));
    assert_eq!(
        t.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Active
    );
    assert_eq!(
        t.get_work_package(package.id).unwrap().status,
        WorkPackageStatus::ReadyForDev
    );

    let _ = t.claim_work_package(package.id).unwrap();
    let _ = t.submit_work_package(package.id, "submit").unwrap();
    let _ = t.record_gate_passed(package.id, "gate passed").unwrap();
    let _ = t.approve_review(package.id, "review approved").unwrap();
    assert_eq!(
        t.complete_merge(package.id).unwrap().status,
        WorkPackageStatus::Done
    );
    let completed = t.complete_initiative(initiative.id).unwrap();
    assert_eq!(completed.status, InitiativeStatus::Completed);
    let events = t.list_timeline_events_after(0).unwrap();
    let last = events.last().expect("completion event");
    assert_eq!(last.event_type, TimelineEventType::InitiativeCompleted);
    assert_eq!(last.payload["to"], "COMPLETED");
    assert!(matches!(
        t.complete_initiative(initiative.id),
        Err(HubError::InitiativeNotActive { .. })
    ));

    let cancel_initiative = create_locked_initiative(&mut t.hub, "# cancellation blueprint");
    let cancel_package = t
        .create_work_packages(
            cancel_initiative.id,
            vec![NewWorkPackage::new("cancellation target")],
        )
        .unwrap()
        .remove(0);
    let decision = t
        .escalate_blueprint(
            cancel_package.id,
            Seat::Architect,
            "blueprint boundary is unclear",
            vec!["clarify".into(), "cancel".into()],
            "ask the owner before proceeding",
        )
        .unwrap();
    assert_eq!(
        t.get_work_package(cancel_package.id).unwrap().status,
        WorkPackageStatus::BlockedOnHuman
    );
    let cancelled = t.cancel_initiative(cancel_initiative.id).unwrap();
    assert_eq!(cancelled.status, InitiativeStatus::Cancelled);
    let final_package = t.get_work_package(cancel_package.id).unwrap();
    assert_eq!(final_package.status, WorkPackageStatus::Cancelled);
    assert_eq!(final_package.paused_from, None);
    assert_eq!(final_package.blocked_from, None);
    let final_decision = t.get_decision(decision.id).unwrap();
    assert_eq!(final_decision.status, DecisionStatus::Resolved);
    assert_eq!(
        final_decision.resolution_action,
        Some(ResolutionActionKind::CancelWorkPackage)
    );
    assert!(
        t.list_decisions(Some(cancel_package.id), Some(DecisionStatus::Open))
            .unwrap()
            .is_empty()
    );
    let events = t.list_timeline_events_after(0).unwrap();
    assert!(events.iter().any(|event| {
        event.event_type == TimelineEventType::InitiativeCancelled
            && event.initiative_id == cancel_initiative.id
            && event.payload["to"] == "CANCELLED"
    }));
    assert!(events.iter().any(|event| {
        event.event_type == TimelineEventType::DecisionResolved
            && event.work_package_id == Some(cancel_package.id)
    }));
    assert!(matches!(
        t.cancel_initiative(cancel_initiative.id),
        Err(HubError::Validation(_))
    ));
}
