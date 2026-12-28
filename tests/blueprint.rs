mod common;

use agent_hub::*;
use common::*;

#[test]
fn locked_blueprint_rejects_seats_and_only_owner_decision_updates_version() {
    let mut t = TestHub::new();
    let initiative = t
        .create_initiative(initiative_request())
        .expect("create initiative");
    assert_eq!(initiative.blueprint_version, 1);
    assert!(!initiative.blueprint_locked);

    assert!(matches!(
        t.update_blueprint(initiative.id, Seat::Lead, "# 交付席越权稿"),
        Err(HubError::Forbidden(_))
    ));
    let drafted = t
        .update_blueprint(initiative.id, Seat::Architect, "# 蓝图 v2（锁定稿）")
        .expect("architect drafts blueprint");
    assert_eq!(drafted.blueprint_version, 2);

    let locked = t.lock_blueprint(initiative.id).expect("lock blueprint");
    assert!(locked.blueprint_locked);
    assert_eq!(locked.blueprint_version, 2);
    for seat in [Seat::Architect, Seat::Lead] {
        assert!(matches!(
            t.update_blueprint(initiative.id, seat, "# 锁定后擅自改写"),
            Err(HubError::BlueprintLocked { .. })
        ));
    }
    let unchanged = t.get_initiative(initiative.id).expect("reload initiative");
    assert_eq!(unchanged.blueprint_markdown, "# 蓝图 v2（锁定稿）");
    assert_eq!(unchanged.blueprint_version, 2);

    let package = t
        .create_work_packages(initiative.id, vec![NewWorkPackage::new("蓝图边界")])
        .expect("create package")
        .remove(0);
    let claimed = t.claim_work_package(package.id).expect("claim");
    assert_eq!(claimed.status, WorkPackageStatus::InDev);

    let decision = t
        .escalate_blueprint(
            package.id,
            Seat::Architect,
            "蓝图未覆盖失败恢复路径",
            vec!["更新蓝图补充失败恢复路径".into(), "取消工作包".into()],
            "建议补充边界后继续，不在蓝图外自行扩展",
        )
        .expect("escalate blueprint boundary");
    assert_eq!(decision.kind, DecisionKind::BlueprintBoundary);
    assert_eq!(decision.status, DecisionStatus::Open);
    assert!(decision.code.starts_with("DEC-"));
    assert_eq!(decision.options.len(), 2);
    assert!(!decision.background.is_empty());
    assert!(!decision.architect_advice.is_empty());
    let blocked = t.get_work_package(package.id).expect("reload blocked");
    assert_eq!(blocked.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(blocked.blocked_from, Some(WorkPackageStatus::InDev));

    // Still read-only until the owner's resolution commits.
    assert!(matches!(
        t.update_blueprint(initiative.id, Seat::Lead, "# 交付席再次改写"),
        Err(HubError::BlueprintLocked { .. })
    ));
    assert!(matches!(
        t.resolve_decision(
            decision.id,
            ResolutionAction::UpdateBlueprint {
                blueprint_markdown: "   ".into(),
            },
            Some("空内容不应放行"),
        ),
        Err(HubError::Validation(_))
    ));
    assert_eq!(
        t.get_decision(decision.id)
            .expect("decision still present")
            .status,
        DecisionStatus::Open
    );
    assert_eq!(
        t.get_initiative(initiative.id)
            .expect("initiative unchanged")
            .blueprint_version,
        2
    );

    let resolved = t
        .resolve_decision(
            decision.id,
            ResolutionAction::UpdateBlueprint {
                blueprint_markdown: "# 蓝图 v3\n补充失败恢复路径".into(),
            },
            Some("主人裁定：补充蓝图后继续"),
        )
        .expect("owner updates blueprint");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    assert_eq!(
        resolved.resolution_action,
        Some(ResolutionActionKind::UpdateBlueprint)
    );
    assert!(resolved.resolved_at.is_some());
    let updated = t.get_initiative(initiative.id).expect("reload initiative");
    assert!(updated.blueprint_locked);
    assert_eq!(updated.blueprint_version, 3);
    assert_eq!(updated.blueprint_markdown, "# 蓝图 v3\n补充失败恢复路径");
    let restored = t.get_work_package(package.id).expect("reload restored");
    assert_eq!(restored.status, WorkPackageStatus::InDev);
    assert_eq!(restored.blocked_from, None);
    assert!(
        t.open_decision_for_work_package(package.id)
            .expect("lookup open decision")
            .is_none()
    );
    assert!(matches!(
        t.resolve_decision(
            decision.id,
            ResolutionAction::AcceptAdvice,
            Some("重复批复"),
        ),
        Err(HubError::DecisionAlreadyResolved { .. })
    ));

    let events = t.list_timeline_events(initiative.id).expect("list events");
    let owner_update = events
        .iter()
        .find(|event| {
            event.event_type == TimelineEventType::BlueprintUpdated && event.actor == Actor::Owner
        })
        .expect("owner blueprint update event");
    assert_eq!(owner_update.payload["version"], 3);
    assert_eq!(owner_update.payload["via_decision"], decision.code);
}

#[test]
fn lock_requires_a_non_empty_blueprint() {
    let mut t = TestHub::new();
    let initiative = t
        .create_initiative(NewInitiative::new(
            "空蓝图不允许锁定",
            env!("CARGO_MANIFEST_DIR"),
            "main",
            "   ",
        ))
        .expect("draft initiative");
    assert!(matches!(
        t.lock_blueprint(initiative.id),
        Err(HubError::Validation(_))
    ));
    let unchanged = t.get_initiative(initiative.id).expect("reload");
    assert!(!unchanged.blueprint_locked);
    assert_eq!(unchanged.blueprint_version, 1);
}
