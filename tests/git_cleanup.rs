mod git_ops_common;

use std::path::PathBuf;

use agent_hub::*;
use git_ops_common::*;

fn merge_package_to_done(
    f: &mut GitFixture,
    claimed: &WorkPackage,
    file_name: &str,
    content: &str,
) -> WorkPackage {
    let worktree = PathBuf::from(
        claimed
            .worktree_path
            .as_deref()
            .expect("claimed package worktree binding"),
    );
    f.write_file(&worktree, file_name, content);
    f.commit_all(&worktree, &format!("implement {file_name}"));
    let summary = format!("submit {file_name}");
    let gate = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, &summary)
        .expect("gate returns");
    assert!(
        gate.is_passed(),
        "gate failed for {file_name}: {:?}",
        gate.evidence()
    );
    let _ = f
        .hub
        .approve_review(claimed.id, "approved for merge")
        .expect("approve review");
    let merged = f
        .engine
        .merge_work_package(&mut f.hub, claimed.id)
        .expect("merge returns");
    assert!(
        matches!(merged, MergeOutcome::Merged { .. }),
        "expected merged outcome, got {merged:?}"
    );
    f.hub
        .get_work_package(claimed.id)
        .expect("reload merged package")
}

fn assert_no_temp_worktrees_or_branches(f: &GitFixture, initiative: &Initiative) {
    assert!(
        f.only_main_worktree_remains(),
        "unexpected worktrees: {:?}",
        f.worktrees()
    );
    assert!(
        f.temp_branches(initiative).is_empty(),
        "unexpected temporary branches: {:?}",
        f.temp_branches(initiative)
    );
    assert!(
        f.branches()
            .iter()
            .all(|branch| !branch.starts_with("hub-wp/")),
        "unexpected hub-wp branches: {:?}",
        f.branches()
    );
    assert!(
        f.branch_exists(&initiative.integration_branch),
        "integration branch must be preserved"
    );
    assert!(f.branch_exists("main"));
}

#[test]
fn complete_initiative_cleans_residual_cancelled_worktree_and_is_idempotent() {
    let mut f = GitFixture::new();
    f.write_repo_file(
        "README.md",
        "# fixture repo\nlocal main edit for completion\n",
    );
    f.write_repo_file("local-note.txt", "keep across complete\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 收口与两级清理");
    let packages = f.create_packages(
        initiative.id,
        vec![package("DONE-A", None), package("CANCEL-B", None)],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    let a_path = f.worktree_path(&initiative, "DONE-A");
    let b_path = f.worktree_path(&initiative, "CANCEL-B");
    let a_branch = f.temp_branch(&initiative, "DONE-A");
    let b_branch = f.temp_branch(&initiative, "CANCEL-B");

    // First-level cleanup happens immediately when A merges successfully.
    let done_a = merge_package_to_done(&mut f, &a, "done-a.txt", "completed A\n");
    assert_eq!(done_a.status, WorkPackageStatus::Done);
    assert_eq!(done_a.worktree_path, None);
    assert_eq!(done_a.branch_name, None);
    assert!(!f.worktree_exists(&a_path));
    assert!(!a_path.exists());
    assert!(!f.branch_exists(&a_branch));
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&b_branch));
    assert_eq!(f.worktrees().len(), 2);
    assert!(f.branch_exists(&initiative.integration_branch));
    assert_eq!(
        f.git_show(&initiative.integration_branch, "done-a.txt"),
        "completed A\n"
    );
    assert_eq!(f.main_state(), main_before);

    // Completion is rejected while B is still non-terminal, without touching
    // B's worktree or changing initiative state.
    let error = f
        .engine
        .complete_initiative(&mut f.hub, initiative.id)
        .expect_err("non-terminal package must block completion");
    assert!(matches!(error, GitOpsError::Hub(HubError::Validation(_))));
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Active
    );
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&b_branch));

    // Cancel B through an owner decision. It becomes terminal (CANCELLED)
    // while its worktree/branch/binding deliberately remain until cleanup.
    let anomaly = f
        .hub
        .report_execution_anomaly(b.id, AnomalyKind::Error, "cancel before completion")
        .expect("anomaly opens a decision");
    let resolved = f
        .hub
        .resolve_decision(
            anomaly.id,
            ResolutionAction::CancelWorkPackage,
            Some("cancel residual work package before completion"),
        )
        .expect("owner cancels B");
    assert_eq!(resolved.status, DecisionStatus::Resolved);
    let cancelled_b = f.hub.get_work_package(b.id).unwrap();
    assert_eq!(cancelled_b.status, WorkPackageStatus::Cancelled);
    assert!(cancelled_b.worktree_path.is_some());
    assert!(cancelled_b.branch_name.is_some());
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&b_branch));

    // Second-level cleanup inside complete_initiative removes B's residual
    // worktree/branch and clears the binding while preserving integration.
    let completed = f
        .engine
        .complete_initiative(&mut f.hub, initiative.id)
        .expect("complete initiative");
    assert_eq!(completed.status, InitiativeStatus::Completed);
    let after = f.hub.list_work_packages(initiative.id).unwrap();
    assert_eq!(after.len(), 2);
    for package in &after {
        assert!(matches!(
            package.status,
            WorkPackageStatus::Done | WorkPackageStatus::Cancelled
        ));
        assert_eq!(package.worktree_path, None);
        assert_eq!(package.branch_name, None);
    }
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    assert!(!b_path.exists());
    assert_eq!(f.main_state(), main_before);
    assert_eq!(
        f.git_show(&initiative.integration_branch, "done-a.txt"),
        "completed A\n"
    );
    let events = f.hub.list_timeline_events(initiative.id).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event_type == TimelineEventType::InitiativeCompleted)
    );

    let report = f
        .engine
        .cleanup_initiative(&mut f.hub, initiative.id)
        .expect("idempotent cleanup after completion");
    assert!(report.removed_worktrees.is_empty(), "{report:?}");
    assert!(report.removed_branches.is_empty(), "{report:?}");
    assert_eq!(report.cleared_bindings, 0);
    assert!(report.pruned);
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Completed
    );
    assert_eq!(f.main_state(), main_before);
}

#[test]
fn cancel_initiative_cancels_active_paused_and_blocked_packages_and_cleans_everything() {
    let mut f = GitFixture::new();
    f.write_repo_file(
        "README.md",
        "# fixture repo\nmain stays dirty during cancel\n",
    );
    f.write_repo_file("local-note.txt", "keep across cancel\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 取消两级清理");
    let packages = f.create_packages(
        initiative.id,
        vec![
            package("CANCEL-A", None),
            package("CANCEL-B", None),
            package("CANCEL-C", None),
        ],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    let c = f
        .engine
        .claim_work_package(&mut f.hub, packages[2].id)
        .expect("claim C");
    let paused_b = f.hub.pause_work_package(b.id).expect("pause B");
    assert_eq!(paused_b.status, WorkPackageStatus::Paused);
    assert_eq!(paused_b.paused_from, Some(WorkPackageStatus::InDev));
    let risk_decision = f
        .hub
        .mark_high_risk(c.id, "sensitive boundary")
        .expect("block C on high risk");
    assert_eq!(risk_decision.kind, DecisionKind::HighRisk);
    let blocked_c = f.hub.get_work_package(c.id).unwrap();
    assert_eq!(blocked_c.status, WorkPackageStatus::BlockedOnHuman);
    assert_eq!(
        f.hub.get_work_package(a.id).unwrap().status,
        WorkPackageStatus::InDev
    );
    assert_eq!(
        f.hub.pause_work_package(b.id).unwrap().status,
        WorkPackageStatus::Paused
    );
    assert_eq!(
        f.hub
            .open_decision_for_work_package(c.id)
            .unwrap()
            .map(|open| open.id),
        Some(risk_decision.id)
    );

    let paths = [
        f.worktree_path(&initiative, "CANCEL-A"),
        f.worktree_path(&initiative, "CANCEL-B"),
        f.worktree_path(&initiative, "CANCEL-C"),
    ];
    let branches = [
        f.temp_branch(&initiative, "CANCEL-A"),
        f.temp_branch(&initiative, "CANCEL-B"),
        f.temp_branch(&initiative, "CANCEL-C"),
    ];
    for path in &paths {
        assert!(f.worktree_exists(path));
    }
    for branch in &branches {
        assert!(f.branch_exists(branch));
    }

    let cancelled = f
        .engine
        .cancel_initiative(&mut f.hub, initiative.id)
        .expect("cancel initiative with cleanup");
    assert_eq!(cancelled.status, InitiativeStatus::Cancelled);
    for package_id in [a.id, b.id, c.id] {
        let package = f.hub.get_work_package(package_id).unwrap();
        assert_eq!(package.status, WorkPackageStatus::Cancelled);
        assert_eq!(package.paused_from, None);
        assert_eq!(package.blocked_from, None);
        assert_eq!(package.worktree_path, None);
        assert_eq!(package.branch_name, None);
    }
    let resolved_risk = f.hub.get_decision(risk_decision.id).unwrap();
    assert_eq!(resolved_risk.status, DecisionStatus::Resolved);
    assert_eq!(
        resolved_risk.resolution_action,
        Some(ResolutionActionKind::CancelWorkPackage)
    );
    assert!(
        f.hub
            .open_decision_for_work_package(c.id)
            .unwrap()
            .is_none()
    );
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    for path in &paths {
        assert!(!path.exists(), "residual worktree dir: {}", path.display());
    }
    assert_eq!(f.main_state(), main_before);

    let events = f.hub.list_timeline_events(initiative.id).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event_type == TimelineEventType::InitiativeCancelled)
    );
    let cancelled_packages: Vec<_> = events
        .iter()
        .filter(|event| {
            event.event_type == TimelineEventType::WorkPackageStateChanged
                && event.payload["reason"] == "initiative_cancelled"
        })
        .collect();
    assert_eq!(cancelled_packages.len(), 3);
    for package_id in [a.id, b.id, c.id] {
        assert!(events.iter().any(|event| {
            event.work_package_id == Some(package_id)
                && event.event_type == TimelineEventType::WorkPackageStateChanged
                && event.payload["reason"] == "initiative_cancelled"
                && event.payload["to"] == "CANCELLED"
        }));
    }
    assert!(events.iter().any(|event| {
        event.event_type == TimelineEventType::DecisionResolved
            && event.work_package_id == Some(c.id)
            && event.payload["decision_id"].as_i64() == Some(risk_decision.id)
            && event.payload["action"] == "CANCEL_WORK_PACKAGE"
    }));

    let cleanup_again = f
        .engine
        .cleanup_initiative(&mut f.hub, initiative.id)
        .expect("cleanup after cancellation is idempotent");
    assert!(cleanup_again.removed_worktrees.is_empty());
    assert!(cleanup_again.removed_branches.is_empty());
    assert_eq!(cleanup_again.cleared_bindings, 0);
    assert!(cleanup_again.pruned);
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Cancelled
    );
    let cancel_again = f
        .engine
        .cancel_initiative(&mut f.hub, initiative.id)
        .expect_err("cancelling a cancelled initiative must fail");
    assert!(matches!(
        cancel_again,
        GitOpsError::Hub(HubError::Validation(_))
    ));
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Cancelled
    );
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    assert_eq!(f.main_state(), main_before);
}

#[test]
fn manual_cleanup_initiative_removes_residuals_preserves_statuses_and_is_idempotent() {
    let mut f = GitFixture::new();
    f.write_repo_file(
        "README.md",
        "# fixture repo\nmain stays dirty during cleanup\n",
    );
    f.write_repo_file("local-note.txt", "keep across manual cleanup\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 手动兜底清理");
    let packages = f.create_packages(
        initiative.id,
        vec![package("MANUAL-A", None), package("MANUAL-B", None)],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    let paused_b = f.hub.pause_work_package(b.id).expect("pause B");
    assert_eq!(paused_b.status, WorkPackageStatus::Paused);
    assert_eq!(paused_b.paused_from, Some(WorkPackageStatus::InDev));
    let a_path = f.worktree_path(&initiative, "MANUAL-A");
    let b_path = f.worktree_path(&initiative, "MANUAL-B");
    let a_branch = f.temp_branch(&initiative, "MANUAL-A");
    let b_branch = f.temp_branch(&initiative, "MANUAL-B");
    // Force cleanup must also remove worktrees containing uncommitted work.
    f.write_file(&a_path, "scratch.tmp", "uncommitted scratch A\n");
    f.write_file(&b_path, "scratch.tmp", "uncommitted scratch B\n");
    assert!(f.worktree_exists(&a_path));
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&a_branch));
    assert!(f.branch_exists(&b_branch));

    let report = f
        .engine
        .cleanup_initiative(&mut f.hub, initiative.id)
        .expect("manual cleanup");
    assert!(
        report
            .removed_worktrees
            .iter()
            .any(|path| path_eq(path, &a_path)),
        "report: {report:?}"
    );
    assert!(
        report
            .removed_worktrees
            .iter()
            .any(|path| path_eq(path, &b_path)),
        "report: {report:?}"
    );
    assert!(report.removed_branches.contains(&a_branch), "{report:?}");
    assert!(report.removed_branches.contains(&b_branch), "{report:?}");
    assert_eq!(report.cleared_bindings, 2);
    assert!(report.pruned);
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    assert!(!a_path.exists());
    assert!(!b_path.exists());
    assert_eq!(f.main_state(), main_before);
    assert!(f.branch_exists(&initiative.integration_branch));

    let after_a = f.hub.get_work_package(a.id).unwrap();
    assert_eq!(after_a.status, WorkPackageStatus::InDev);
    assert_eq!(after_a.paused_from, None);
    assert_eq!(after_a.worktree_path, None);
    assert_eq!(after_a.branch_name, None);
    let after_b = f.hub.get_work_package(b.id).unwrap();
    assert_eq!(after_b.status, WorkPackageStatus::Paused);
    assert_eq!(after_b.paused_from, Some(WorkPackageStatus::InDev));
    assert_eq!(after_b.worktree_path, None);
    assert_eq!(after_b.branch_name, None);
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Active
    );

    let second = f
        .engine
        .cleanup_initiative(&mut f.hub, initiative.id)
        .expect("manual cleanup is idempotent");
    assert!(second.removed_worktrees.is_empty(), "{second:?}");
    assert!(second.removed_branches.is_empty(), "{second:?}");
    assert_eq!(second.cleared_bindings, 0);
    assert!(second.pruned);
    assert_no_temp_worktrees_or_branches(&f, &initiative);
    assert_eq!(f.main_state(), main_before);
    assert_eq!(
        f.hub.get_work_package(a.id).unwrap().status,
        WorkPackageStatus::InDev
    );
    let still_paused = f.hub.get_work_package(b.id).unwrap();
    assert_eq!(still_paused.status, WorkPackageStatus::Paused);
    assert_eq!(still_paused.paused_from, Some(WorkPackageStatus::InDev));
    assert_eq!(still_paused.worktree_path, None);
    assert_eq!(still_paused.branch_name, None);
}
