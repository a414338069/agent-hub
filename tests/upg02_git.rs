mod git_ops_common;

use std::fs;

use agent_hub::*;
use git_ops_common::*;

#[test]
fn clean_merge_takes_merge_tree_fast_path_without_touching_helper_worktree() {
    let mut fixture = GitFixture::new();
    let initiative = fixture.create_locked_initiative("# 无盘快速合入");
    let package = fixture.create_package(initiative.id, "FAST-MERGE", None);
    let claimed = fixture
        .engine
        .claim_work_package(&mut fixture.hub, package.id)
        .expect("claim package");
    let worktree = fixture.worktree_path(&initiative, "FAST-MERGE");
    fixture.write_file(
        &worktree,
        "fast-merge.txt",
        "merged without a helper worktree\n",
    );
    fixture.commit_all(&worktree, "implement fast merge target");
    let gate = fixture
        .engine
        .submit_work_package(&mut fixture.hub, claimed.id, "ready for fast merge")
        .expect("gate");
    assert!(gate.is_passed(), "{:?}", gate.evidence());
    let approved = fixture
        .hub
        .approve_review(claimed.id, "approved for merge-tree")
        .expect("approve");
    assert_eq!(approved.status, WorkPackageStatus::Merging);

    // A sentinel file at the legacy helper path makes any fallback worktree
    // creation fail. A clean merge must succeed via `git merge-tree` anyway.
    let helper = fixture
        .worktree_root
        .join(&initiative.code)
        .join(".integration");
    fs::create_dir_all(helper.parent().expect("helper parent")).expect("helper parent");
    fs::write(&helper, "sentinel: no helper worktree may be created").expect("sentinel");

    let merged = fixture
        .engine
        .merge_work_package(&mut fixture.hub, claimed.id)
        .expect("fast merge");
    assert!(matches!(merged, MergeOutcome::Merged { .. }), "{merged:?}");
    assert_eq!(merged.work_package().status, WorkPackageStatus::Done);
    assert_eq!(
        fixture.git_show(&initiative.integration_branch, "fast-merge.txt"),
        "merged without a helper worktree\n"
    );
    assert!(
        helper.is_file(),
        "fast path must leave legacy helper path alone"
    );
    assert!(
        !fixture.worktree_exists(&helper),
        "sentinel is not a registered Git worktree"
    );
}

#[test]
fn merge_tree_fast_path_creates_a_two_parent_merge_commit() {
    let mut fixture = GitFixture::new();
    let initiative = fixture.create_locked_initiative("# merge-tree 父提交");
    let package = fixture.create_package(initiative.id, "PARENTS", None);
    let claimed = fixture
        .engine
        .claim_work_package(&mut fixture.hub, package.id)
        .expect("claim package");
    let worktree = fixture.worktree_path(&initiative, "PARENTS");
    fixture.write_file(&worktree, "parents.txt", "two parents\n");
    fixture.commit_all(&worktree, "commit for merge");
    assert!(
        fixture
            .engine
            .submit_work_package(&mut fixture.hub, claimed.id, "ready")
            .expect("gate")
            .is_passed()
    );
    fixture
        .hub
        .approve_review(claimed.id, "approve")
        .expect("approve");
    let merged = fixture
        .engine
        .merge_work_package(&mut fixture.hub, claimed.id)
        .expect("merge");
    assert!(matches!(merged, MergeOutcome::Merged { .. }));

    let parents = fixture.git(
        &fixture.repo,
        &[
            "rev-list",
            "--parents",
            "-n",
            "1",
            &initiative.integration_branch,
        ],
    );
    let fields: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        fields.len(),
        3,
        "merge commit must have two parents: {parents}"
    );
    assert_eq!(
        fixture.git_show(&initiative.integration_branch, "parents.txt"),
        "two parents\n"
    );
}
