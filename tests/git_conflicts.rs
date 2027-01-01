mod git_ops_common;

use std::path::PathBuf;

use agent_hub::*;
use git_ops_common::*;

#[test]
fn merge_conflict_self_resolves_three_times_then_fourth_escalates_and_resolved_merge_succeeds() {
    let mut f = GitFixture::new();
    // Dirty main checkout: every Git operation below must leave this verbatim.
    f.write_repo_file(
        "README.md",
        "# fixture repo\nlocal uncommitted conflict-test edit\n",
    );
    f.write_repo_file("local-note.txt", "preserve this untracked note\n");
    let main_before = f.main_state();

    let initiative = f.create_locked_initiative("# 冲突闭环");
    let packages = f.create_packages(
        initiative.id,
        vec![package("CONFLICT-A", None), package("CONFLICT-B", None)],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    let a_path = PathBuf::from(a.worktree_path.clone().expect("A worktree"));
    let b_path = PathBuf::from(b.worktree_path.clone().expect("B worktree"));
    let a_branch = f.temp_branch(&initiative, "CONFLICT-A");
    let b_branch = f.temp_branch(&initiative, "CONFLICT-B");
    let helper_path = f.worktree_root.join(&initiative.code).join(".integration");
    assert_eq!(f.main_state(), main_before);

    // Both isolated worktrees change the same line, starting from the same
    // integration base.
    f.write_file(&a_path, "shared.txt", "from alpha\n");
    f.commit_all(&a_path, "A edits shared line");
    f.write_file(&b_path, "shared.txt", "from beta\n");
    f.commit_all(&b_path, "B edits shared line");

    // A merges first.
    let gate_a = f
        .engine
        .submit_work_package(&mut f.hub, a.id, "A submit")
        .expect("gate A");
    assert!(gate_a.is_passed());
    let _ = f.hub.approve_review(a.id, "A approved").unwrap();
    let merged_a = f
        .engine
        .merge_work_package(&mut f.hub, a.id)
        .expect("merge A");
    assert!(matches!(merged_a, MergeOutcome::Merged { .. }));
    assert_eq!(merged_a.work_package().status, WorkPackageStatus::Done);
    assert_eq!(
        f.git_show(&initiative.integration_branch, "shared.txt"),
        "from alpha\n"
    );
    assert!(!f.worktree_exists(&a_path));
    assert!(!f.branch_exists(&a_branch));
    let integration_after_a = f
        .git(&f.repo, &["rev-parse", &initiative.integration_branch])
        .trim()
        .to_owned();

    // Default max_conflict_retries=3: each of the first three conflicts aborts
    // the merge, removes the helper worktree, keeps B's worktree and branch for
    // self-resolution, increments the counter and returns to IN_DEV without a
    // decision. The integration branch and the dirty main checkout stay intact.
    for attempt in 1..=3_u32 {
        let gate_b = f
            .engine
            .submit_work_package(&mut f.hub, b.id, &format!("B submit attempt {attempt}"))
            .expect("gate B attempt");
        assert!(gate_b.is_passed());
        assert_eq!(gate_b.work_package().status, WorkPackageStatus::InReview);
        assert_eq!(gate_b.work_package().conflict_retries, attempt - 1);
        let approved = f.hub.approve_review(b.id, "B approved attempt").unwrap();
        assert_eq!(approved.status, WorkPackageStatus::Merging);
        assert_eq!(approved.conflict_retries, attempt - 1);
        let conflict = f
            .engine
            .merge_work_package(&mut f.hub, b.id)
            .expect("merge attempt returns a conflict outcome");
        match conflict {
            MergeOutcome::Conflict {
                work_package,
                detail,
                decision,
            } => {
                assert_eq!(work_package.status, WorkPackageStatus::InDev);
                assert_eq!(work_package.blocked_from, None);
                assert_eq!(work_package.conflict_retries, attempt);
                assert_eq!(work_package.review_round, 1);
                assert_eq!(work_package.gate_failures, 0);
                assert_eq!(
                    work_package.worktree_path.as_deref(),
                    Some(b_path.to_string_lossy().as_ref())
                );
                assert_eq!(work_package.branch_name.as_deref(), Some(b_branch.as_str()));
                assert!(decision.is_none());
                assert!(
                    detail.to_lowercase().contains("conflict"),
                    "detail: {detail}"
                );
                assert!(detail.contains("shared.txt"), "detail: {detail}");
                assert!(
                    detail.contains(&initiative.integration_branch),
                    "detail: {detail}"
                );
            }
            other => panic!("expected conflict outcome, got {other:?}"),
        }
        assert!(
            f.hub
                .open_decision_for_work_package(b.id)
                .unwrap()
                .is_none(),
            "attempt {attempt} within budget must not open a decision"
        );
        assert_eq!(
            f.git(&f.repo, &["rev-parse", &initiative.integration_branch])
                .trim(),
            integration_after_a,
            "aborted merge must leave the integration branch untouched"
        );
        assert_eq!(
            f.git_show(&initiative.integration_branch, "shared.txt"),
            "from alpha\n"
        );
        assert_eq!(f.main_state(), main_before);
        assert!(!helper_path.exists());
        assert!(!f.worktree_exists(&helper_path));
        assert_eq!(f.worktrees().len(), 2);
        assert!(f.worktree_exists(&b_path));
        assert!(f.branch_exists(&b_branch));
        assert_eq!(f.temp_branches(&initiative), vec![b_branch.clone()]);
        assert_eq!(
            f.git(
                &b_path,
                &["status", "--porcelain=v1", "--untracked-files=all"]
            )
            .trim(),
            "",
            "merge --abort must leave B's worktree clean"
        );
    }

    // Fourth attempt without resolving still conflicts: the default budget is
    // exceeded, so B blocks on human with a MERGE_CONFLICT decision.
    let gate_b_fourth = f
        .engine
        .submit_work_package(&mut f.hub, b.id, "B fourth submit")
        .expect("fourth gate B");
    assert!(gate_b_fourth.is_passed());
    assert_eq!(
        gate_b_fourth.work_package().status,
        WorkPackageStatus::InReview
    );
    assert_eq!(gate_b_fourth.work_package().conflict_retries, 3);
    let _ = f.hub.approve_review(b.id, "B fourth approval").unwrap();
    let fourth = f
        .engine
        .merge_work_package(&mut f.hub, b.id)
        .expect("fourth merge attempt returns a conflict outcome");
    let (fourth_detail, fourth_decision) = match fourth {
        MergeOutcome::Conflict {
            work_package,
            detail,
            decision,
        } => {
            assert_eq!(work_package.status, WorkPackageStatus::BlockedOnHuman);
            assert_eq!(work_package.blocked_from, Some(WorkPackageStatus::Merging));
            assert_eq!(work_package.conflict_retries, 4);
            assert_eq!(work_package.review_round, 1);
            assert_eq!(
                work_package.worktree_path.as_deref(),
                Some(b_path.to_string_lossy().as_ref())
            );
            assert_eq!(work_package.branch_name.as_deref(), Some(b_branch.as_str()));
            (
                detail,
                decision.expect("fourth conflict must return the generated decision"),
            )
        }
        other => panic!("expected fourth conflict outcome, got {other:?}"),
    };
    assert!(
        fourth_detail.contains("shared.txt"),
        "detail: {fourth_detail}"
    );
    assert_eq!(fourth_decision.kind, DecisionKind::MergeConflict);
    assert_eq!(fourth_decision.status, DecisionStatus::Open);
    assert!(
        fourth_decision.background.contains("冲突"),
        "default conflict narrative must be localized: {}",
        fourth_decision.background
    );
    assert!(
        fourth_decision
            .background
            .contains("已尝试 4 次（max_conflict_retries=3）"),
        "decision background must report the exceeded default budget: {}",
        fourth_decision.background
    );
    assert_eq!(
        fourth_decision.recommended_action,
        Some(ResolutionActionKind::ResetRetriesAndContinue)
    );
    assert!(fourth_decision.background.contains("shared.txt"));
    assert!(
        fourth_decision.background.contains("git output tail:"),
        "decision background must retain the Git conflict evidence: {}",
        fourth_decision.background
    );
    assert!(!fourth_decision.options.is_empty());
    assert!(!fourth_decision.architect_advice.is_empty());
    assert_eq!(
        f.hub
            .open_decision_for_work_package(b.id)
            .unwrap()
            .map(|open| open.id),
        Some(fourth_decision.id)
    );
    assert_eq!(f.main_state(), main_before);
    assert!(!helper_path.exists());
    assert_eq!(f.worktrees().len(), 2);
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&b_branch));
    assert_eq!(
        f.git(&f.repo, &["rev-parse", &initiative.integration_branch])
            .trim(),
        integration_after_a
    );
    assert_eq!(
        f.git_show(&initiative.integration_branch, "shared.txt"),
        "from alpha\n"
    );
    assert!(f.branch_exists(&initiative.integration_branch));
    assert!(!f.branch_exists(&a_branch));

    // Owner resets the conflict budget, then the package really resolves the
    // conflict in its own worktree by merging the integration branch.
    let resolved_decision = f
        .hub
        .resolve_decision(
            fourth_decision.id,
            ResolutionAction::ResetRetriesAndContinue,
            Some("resolve the conflict in the package worktree and retry"),
        )
        .expect("owner resets counters");
    assert_eq!(resolved_decision.status, DecisionStatus::Resolved);
    let after_reset = f.hub.get_work_package(b.id).unwrap();
    assert_eq!(after_reset.status, WorkPackageStatus::InDev);
    assert_eq!(after_reset.conflict_retries, 0);
    assert_eq!(
        after_reset.review_round, 1,
        "precise merge-conflict reset preserves the completed review round"
    );
    assert_eq!(after_reset.gate_failures, 0);
    assert_eq!(after_reset.blocked_from, None);
    assert_eq!(
        after_reset.worktree_path.as_deref(),
        Some(b_path.to_string_lossy().as_ref())
    );
    assert_eq!(after_reset.branch_name.as_deref(), Some(b_branch.as_str()));

    let worktree_merge = f.git_raw(
        &b_path,
        &["merge", "--no-ff", &initiative.integration_branch],
    );
    assert!(
        !worktree_merge.status.success(),
        "merging the integration branch inside B's worktree must conflict"
    );
    let pending = f.git(&b_path, &["status", "--porcelain=v1"]);
    assert!(
        pending.lines().any(|line| line.contains("UU shared.txt")),
        "expected unmerged shared.txt, got:\n{pending}"
    );
    f.write_file(&b_path, "shared.txt", "resolved alpha + beta\n");
    f.git(&b_path, &["add", "shared.txt"]);
    f.git(&b_path, &["commit", "-m", "resolve shared.txt conflict"]);
    assert_eq!(
        f.git(
            &b_path,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        )
        .trim(),
        ""
    );

    // Next attempt passes the gate, is approved and merges cleanly.
    let gate_resolved = f
        .engine
        .submit_work_package(&mut f.hub, b.id, "B resolved submission")
        .expect("resolved gate");
    let GateOutcome::Passed { evidence, .. } = &gate_resolved else {
        panic!(
            "resolved branch must pass gate: {:?}",
            gate_resolved.evidence()
        );
    };
    assert!(evidence.clean);
    assert!(evidence.commit_count >= 1);
    assert!(evidence.diff_stat.contains("shared.txt"));
    assert!(evidence.diff_preview.contains("+resolved alpha + beta"));
    let _ = f.hub.approve_review(b.id, "B final approval").unwrap();
    let resolved_merge = f
        .engine
        .merge_work_package(&mut f.hub, b.id)
        .expect("resolved merge succeeds");
    assert!(matches!(resolved_merge, MergeOutcome::Merged { .. }));
    let done_b = resolved_merge.work_package();
    assert_eq!(done_b.status, WorkPackageStatus::Done);
    assert_eq!(done_b.worktree_path, None);
    assert_eq!(done_b.branch_name, None);
    assert_eq!(done_b.conflict_retries, 0);
    assert_eq!(
        f.git_show(&initiative.integration_branch, "shared.txt"),
        "resolved alpha + beta\n"
    );
    assert!(f.branch_exists(&initiative.integration_branch));
    assert!(!f.branch_exists(&b_branch));
    assert!(!f.worktree_exists(&b_path));
    assert!(!b_path.exists());
    assert!(!helper_path.exists());
    assert!(f.only_main_worktree_remains());
    assert!(f.temp_branches(&initiative).is_empty());
    assert_eq!(f.main_state(), main_before);
    assert_eq!(
        std::fs::read_to_string(f.repo.join("local-note.txt")).unwrap(),
        "preserve this untracked note\n"
    );
    assert_eq!(
        f.hub.get_initiative(initiative.id).unwrap().status,
        InitiativeStatus::Active
    );
}
