mod git_ops_common;

use std::path::Path;

use agent_hub::*;
use git_ops_common::*;

#[test]
fn parallel_worktrees_are_isolated_and_merges_leave_main_checkout_untouched() {
    let mut f = GitFixture::new();
    // Pre-existing local work in the user's main checkout must survive every
    // WP-02 operation verbatim.
    f.write_repo_file("README.md", "# fixture repo\nlocal uncommitted change\n");
    f.write_repo_file("local-note.txt", "keep this untracked file\n");
    let main_before = f.main_state();
    assert_eq!(main_before.branch, "main");
    assert!(main_before.status.contains("README.md"));
    assert!(main_before.status.contains("local-note.txt"));

    let initiative = f.create_locked_initiative("# 并行隔离");
    let packages = f.create_packages(
        initiative.id,
        vec![package("ISO-A", None), package("ISO-B", None)],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    assert_eq!(a.status, WorkPackageStatus::InDev);
    assert_eq!(b.status, WorkPackageStatus::InDev);
    assert_eq!(a.review_round, 0);
    assert_eq!(b.review_round, 0);
    let a_path = f.worktree_path(&initiative, "ISO-A");
    let b_path = f.worktree_path(&initiative, "ISO-B");
    let a_branch = f.temp_branch(&initiative, "ISO-A");
    let b_branch = f.temp_branch(&initiative, "ISO-B");
    let a_after = f.hub.get_work_package(a.id).unwrap();
    let b_after = f.hub.get_work_package(b.id).unwrap();
    assert!(path_eq(
        Path::new(a_after.worktree_path.as_deref().unwrap()),
        &a_path
    ));
    assert!(path_eq(
        Path::new(b_after.worktree_path.as_deref().unwrap()),
        &b_path
    ));
    assert_eq!(a_after.branch_name.as_deref(), Some(a_branch.as_str()));
    assert_eq!(b_after.branch_name.as_deref(), Some(b_branch.as_str()));
    assert!(f.branch_exists(&initiative.integration_branch));
    assert!(f.worktree_exists(&a_path));
    assert!(f.worktree_exists(&b_path));
    assert_ne!(a_path, b_path);
    assert_eq!(f.main_state(), main_before);

    f.write_file(&a_path, "a.txt", "alpha from A\n");
    f.commit_all(&a_path, "implement A");
    f.write_file(&b_path, "b.txt", "beta from B\n");
    f.commit_all(&b_path, "implement B");
    assert!(!a_path.join("b.txt").exists());
    assert!(!b_path.join("a.txt").exists());
    let integration_before = f
        .git(&f.repo, &["rev-parse", &initiative.integration_branch])
        .trim()
        .to_owned();
    let integration_a_file = f.git_raw(
        &f.repo,
        &["show", &format!("{}:a.txt", initiative.integration_branch)],
    );
    assert!(!integration_a_file.status.success());

    let gate_a = f
        .engine
        .submit_work_package(&mut f.hub, a.id, "A ready for review")
        .expect("gate A");
    assert!(gate_a.is_passed());
    assert_eq!(gate_a.work_package().status, WorkPackageStatus::InReview);
    let merging_a = f.hub.approve_review(a.id, "A approved").unwrap();
    assert_eq!(merging_a.status, WorkPackageStatus::Merging);
    let merged_a = f
        .engine
        .merge_work_package(&mut f.hub, a.id)
        .expect("merge A");
    assert!(matches!(merged_a, MergeOutcome::Merged { .. }));
    let done_a = merged_a.work_package();
    assert_eq!(done_a.status, WorkPackageStatus::Done);
    assert_eq!(done_a.worktree_path, None);
    assert_eq!(done_a.branch_name, None);
    assert!(!f.worktree_exists(&a_path));
    assert!(!f.branch_exists(&a_branch));
    assert!(f.worktree_exists(&b_path));
    assert!(f.branch_exists(&b_branch));
    assert!(f.branch_exists(&initiative.integration_branch));
    assert_ne!(
        integration_before,
        f.git(&f.repo, &["rev-parse", &initiative.integration_branch])
            .trim()
    );
    assert_eq!(
        f.git_show(&initiative.integration_branch, "a.txt"),
        "alpha from A\n"
    );
    let integration_b_file = f.git_raw(
        &f.repo,
        &["show", &format!("{}:b.txt", initiative.integration_branch)],
    );
    assert!(!integration_b_file.status.success());
    assert_eq!(f.main_state(), main_before);

    let gate_b = f
        .engine
        .submit_work_package(&mut f.hub, b.id, "B ready for review")
        .expect("gate B");
    assert!(gate_b.is_passed());
    let _ = f.hub.approve_review(b.id, "B approved").unwrap();
    let merged_b = f
        .engine
        .merge_work_package(&mut f.hub, b.id)
        .expect("merge B");
    assert!(matches!(merged_b, MergeOutcome::Merged { .. }));
    let done_b = merged_b.work_package();
    assert_eq!(done_b.status, WorkPackageStatus::Done);
    assert_eq!(done_b.worktree_path, None);
    assert_eq!(done_b.branch_name, None);
    assert!(!f.worktree_exists(&b_path));
    assert!(!f.branch_exists(&b_branch));
    assert!(f.only_main_worktree_remains());
    assert_eq!(
        f.git_show(&initiative.integration_branch, "a.txt"),
        "alpha from A\n"
    );
    assert_eq!(
        f.git_show(&initiative.integration_branch, "b.txt"),
        "beta from B\n"
    );
    assert!(f.branch_exists(&initiative.integration_branch));
    assert!(f.branch_exists("main"));
    assert_eq!(f.main_state(), main_before);
    assert_eq!(
        std::fs::read_to_string(f.repo.join("local-note.txt")).unwrap(),
        "keep this untracked file\n"
    );
}

#[test]
fn integration_branch_setup_is_idempotent_and_rejects_the_base_branch() {
    let mut f = GitFixture::new();
    f.write_repo_file("README.md", "# fixture repo\ndirty main\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 幂等集成分支");
    let first = f
        .engine
        .ensure_integration_branch(&f.hub, initiative.id)
        .expect("first ensure");
    assert!(first.created);
    assert_eq!(first.integration_branch, initiative.integration_branch);
    let head = f
        .git(&f.repo, &["rev-parse", &initiative.integration_branch])
        .trim()
        .to_owned();
    let second = f
        .engine
        .ensure_integration_branch(&f.hub, initiative.id)
        .expect("second ensure");
    assert!(!second.created);
    assert_eq!(second.integration_branch, initiative.integration_branch);
    assert_eq!(
        head,
        f.git(&f.repo, &["rev-parse", &initiative.integration_branch])
            .trim()
    );
    assert!(f.branch_exists("main"));
    assert!(f.branch_exists(&initiative.integration_branch));
    assert_eq!(f.main_state(), main_before);

    let mut invalid_request = NewInitiative::new(
        "集成分支不能等于基准分支",
        f.repo.to_string_lossy().into_owned(),
        "main",
        "# 蓝图",
    );
    invalid_request.integration_branch = Some("main".into());
    let invalid = f
        .hub
        .create_initiative(invalid_request)
        .expect("create invalid initiative");
    let error = f
        .engine
        .ensure_integration_branch(&f.hub, invalid.id)
        .expect_err("base branch must be protected");
    assert!(matches!(error, GitOpsError::Validation(_)));
    assert_eq!(f.main_state(), main_before);

    let package = f.create_package(initiative.id, "BIND-A", None);
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim bind test");
    let path = claimed.worktree_path.clone().unwrap();
    let branch = claimed.branch_name.clone().unwrap();
    let same = f
        .hub
        .bind_worktree(package.id, &path, &branch)
        .expect("same binding is idempotent");
    assert_eq!(same.worktree_path.as_deref(), Some(path.as_str()));
    let error = f
        .hub
        .bind_worktree(package.id, "C:/somewhere/else", "hub/other/branch")
        .expect_err("a different binding must not overwrite");
    assert!(matches!(error, HubError::Validation(_)));
    let unchanged = f.hub.get_work_package(package.id).unwrap();
    assert_eq!(unchanged.worktree_path.as_deref(), Some(path.as_str()));
    assert_eq!(unchanged.branch_name.as_deref(), Some(branch.as_str()));
}

#[test]
fn merge_refuses_when_integration_branch_is_checked_out_by_the_main_worktree() {
    let mut f = GitFixture::new();
    let initiative = f.create_locked_initiative("# 保护主仓库");
    let package = f.create_package(initiative.id, "PROTECT-A", None);
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim");
    let worktree = Path::new(claimed.worktree_path.as_deref().unwrap());
    f.write_file(worktree, "protected.txt", "content\n");
    f.commit_all(worktree, "implement protected");
    let gate = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "submit")
        .expect("gate");
    assert!(gate.is_passed());
    let _ = f
        .hub
        .approve_review(claimed.id, "approved")
        .expect("approve");
    // Simulate the user deliberately checking out the integration branch in
    // their own main worktree. The engine must refuse rather than merge there.
    f.git(&f.repo, &["checkout", &initiative.integration_branch]);
    let guarded_head = f.git(&f.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let error = f
        .engine
        .merge_work_package(&mut f.hub, claimed.id)
        .expect_err("must refuse checked-out integration branch");
    assert!(matches!(
        error,
        GitOpsError::IntegrationBranchCheckedOut { .. }
    ));
    assert_eq!(
        f.git(&f.repo, &["branch", "--show-current"]).trim(),
        initiative.integration_branch
    );
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD"]).trim(), guarded_head);
    assert!(f.worktree_exists(worktree));
    assert!(f.branch_exists(&f.temp_branch(&initiative, "PROTECT-A")));
    assert_eq!(
        f.hub.get_work_package(claimed.id).unwrap().status,
        WorkPackageStatus::Merging
    );
}
