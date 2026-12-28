mod git_ops_common;

use std::path::Path;

use agent_hub::*;
use git_ops_common::*;

fn latest_event(
    f: &GitFixture,
    work_package_id: i64,
    event_type: TimelineEventType,
) -> TimelineEvent {
    f.hub
        .timeline_for_work_package(work_package_id)
        .expect("read timeline")
        .into_iter()
        .rev()
        .find(|event| event.event_type == event_type)
        .unwrap_or_else(|| panic!("missing timeline event {event_type}"))
}

#[test]
fn gate_rejects_dirty_worktree_but_ignores_gitignored_files() {
    let mut f = GitFixture::new();
    let initiative = f.create_locked_initiative("# 门禁脏工作区");
    let package = f.create_package(initiative.id, "GATE-DIRTY", None);
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    f.write_file(worktree, "dirty-base.txt", "committed baseline\n");
    f.commit_all(worktree, "clean baseline commit");

    // Ignored files are allowed; tracked edits and non-ignored untracked files
    // are real dirty evidence.
    f.write_file(worktree, "ignored.txt", "ignored build artifact\n");
    f.write_file(
        worktree,
        "README.md",
        "# fixture repo\ndirty tracked change\n",
    );
    f.write_file(worktree, "untracked.txt", "must be reported\n");
    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "dirty submission")
        .expect("gate returns a normal failure outcome");
    let GateOutcome::Failed {
        work_package,
        evidence,
        decision,
    } = outcome
    else {
        panic!("dirty worktree must fail the gate");
    };
    assert_eq!(work_package.status, WorkPackageStatus::InDev);
    assert_eq!(work_package.gate_failures, 1);
    assert_eq!(work_package.review_round, 0);
    assert!(
        decision.is_none(),
        "first failure must not create a decision"
    );
    assert!(
        f.hub
            .open_decision_for_work_package(claimed.id)
            .expect("lookup open decision")
            .is_none()
    );
    assert!(!evidence.passed && !evidence.clean);
    assert_eq!(evidence.commit_count, 1);
    let reasons = evidence.failure_reasons.join("\n");
    assert!(reasons.contains("not clean"), "reasons: {reasons}");
    assert!(reasons.contains("untracked.txt"), "reasons: {reasons}");
    assert!(reasons.contains("README.md"), "reasons: {reasons}");
    assert!(
        !reasons.contains("ignored.txt"),
        "ignored files must not count as dirty: {reasons}"
    );
    assert!(evidence.diff_stat.contains("dirty-base.txt"));

    let submission = latest_event(&f, claimed.id, TimelineEventType::SubmissionReceived);
    assert_eq!(submission.payload["passed"].as_bool(), Some(false));
    assert_eq!(submission.payload["clean"].as_bool(), Some(false));
    assert_eq!(
        submission.payload["diff_stat"].as_str(),
        Some(evidence.diff_stat.as_str())
    );
    let failed_event = latest_event(&f, claimed.id, TimelineEventType::GateFailed);
    assert!(
        failed_event.payload["summary"]
            .as_str()
            .expect("summary string")
            .contains("not clean")
    );
    assert!(
        failed_event.payload["summary"]
            .as_str()
            .expect("summary string")
            .contains("untracked.txt")
    );
    assert!(f.worktree_exists(worktree));
}

#[test]
fn gate_rejects_no_new_commit_then_accepts_a_real_commit() {
    let mut f = GitFixture::new();
    let initiative = f.create_locked_initiative("# 门禁无新提交");
    let package = f.create_package(initiative.id, "GATE-NOCOMMIT", None);
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    // The only file is ignored, so cleanliness passes and the sole failure is
    // the missing commit relative to the integration branch.
    f.write_file(
        worktree,
        "ignored.txt",
        "ignored file does not dirty status\n",
    );
    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "empty submission")
        .expect("gate returns a normal failure outcome");
    let GateOutcome::Failed {
        work_package,
        evidence,
        decision,
    } = outcome
    else {
        panic!("no new commit must fail the gate");
    };
    assert_eq!(work_package.status, WorkPackageStatus::InDev);
    assert_eq!(work_package.gate_failures, 1);
    assert!(decision.is_none());
    assert!(evidence.clean, "ignored file must leave the worktree clean");
    assert_eq!(evidence.commit_count, 0);
    assert!(evidence.diff_stat.trim().is_empty());
    let reasons = evidence.failure_reasons.join("\n");
    assert!(
        reasons.contains("no new commits relative to integration branch"),
        "reasons: {reasons}"
    );
    assert!(!reasons.contains("not clean"), "reasons: {reasons}");

    // A real clean commit in the isolated worktree flips the same gate pass.
    f.write_file(worktree, "feature.txt", "real implementation\n");
    f.commit_all(worktree, "implement feature");
    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "real submission")
        .expect("second gate run");
    let GateOutcome::Passed {
        work_package,
        evidence,
    } = outcome
    else {
        panic!("clean commit must pass the gate: {:?}", outcome.evidence());
    };
    assert_eq!(work_package.status, WorkPackageStatus::InReview);
    assert_eq!(work_package.review_round, 1);
    assert_eq!(work_package.gate_failures, 0);
    assert!(evidence.passed && evidence.clean);
    assert_eq!(evidence.commit_count, 1);
    assert!(evidence.diff_stat.contains("feature.txt"));
    let submission = latest_event(&f, claimed.id, TimelineEventType::SubmissionReceived);
    assert_eq!(submission.payload["commit_count"].as_u64(), Some(1));
    assert_eq!(
        submission.payload["diff_stat"].as_str(),
        Some(evidence.diff_stat.as_str())
    );
    assert_eq!(submission.payload["passed"].as_bool(), Some(true));
}

#[test]
fn gate_rejects_failing_verify_cmd_three_times_and_opens_rework_breaker() {
    let mut f = GitFixture::new();
    f.write_repo_file("README.md", "# fixture repo\nmain stays dirty\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 门禁 verify 熔断");
    let package = f.create_package(initiative.id, "GATE-VERIFY-FAIL", Some(FAIL_VERIFY_CMD));
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    f.write_file(
        worktree,
        "verify-target.txt",
        "content under verification\n",
    );
    f.commit_all(worktree, "implement verify target");

    let mut last_decision = None;
    for attempt in 1..=3_u32 {
        let outcome = f
            .engine
            .submit_work_package(&mut f.hub, claimed.id, &format!("verify attempt {attempt}"))
            .expect("gate returns a normal failure outcome");
        let GateOutcome::Failed {
            work_package,
            evidence,
            decision,
        } = outcome
        else {
            panic!("failing verify_cmd must fail attempt {attempt}");
        };
        assert_eq!(work_package.gate_failures, attempt);
        assert!(
            evidence.clean,
            "this fixture isolates verify_cmd as the failing check"
        );
        assert_eq!(evidence.commit_count, 1);
        assert_eq!(evidence.verify_exit_code, Some(7));
        assert!(
            evidence.verify_output.contains("VERIFY-FAIL"),
            "verify output: {:?}",
            evidence.verify_output
        );
        assert!(evidence.failure_reasons.iter().any(|reason| {
            reason.contains("verify_cmd failed")
                && reason.contains("exit code")
                && reason.contains("VERIFY-FAIL")
        }));
        if attempt < 3 {
            assert_eq!(work_package.status, WorkPackageStatus::InDev);
            assert_eq!(work_package.blocked_from, None);
            assert!(decision.is_none());
            assert!(
                f.hub
                    .open_decision_for_work_package(claimed.id)
                    .unwrap()
                    .is_none()
            );
        } else {
            assert_eq!(work_package.status, WorkPackageStatus::BlockedOnHuman);
            assert_eq!(
                work_package.blocked_from,
                Some(WorkPackageStatus::GateChecking)
            );
            assert_eq!(work_package.review_round, 0);
            let decision = decision.expect("third consecutive failure must open a decision");
            assert_eq!(decision.kind, DecisionKind::ReworkBreaker);
            assert_eq!(decision.status, DecisionStatus::Open);
            assert!(decision.background.to_lowercase().contains("gate"));
            assert!(decision.background.contains("verify_cmd failed"));
            assert!(
                decision.background.contains("VERIFY-FAIL"),
                "decision background must carry real evidence: {}",
                decision.background
            );
            assert!(!decision.options.is_empty());
            assert!(!decision.architect_advice.is_empty());
            last_decision = Some(decision);
        }
    }

    let decision = last_decision.expect("decision captured on third failure");
    assert_eq!(
        f.hub
            .open_decision_for_work_package(claimed.id)
            .unwrap()
            .map(|open| open.id),
        Some(decision.id)
    );
    let failed_events: Vec<_> = f
        .hub
        .timeline_for_work_package(claimed.id)
        .unwrap()
        .into_iter()
        .filter(|event| event.event_type == TimelineEventType::GateFailed)
        .collect();
    assert_eq!(failed_events.len(), 3);
    assert!(
        failed_events
            .iter()
            .all(|event| event.payload["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains("verify_cmd failed")
                    && summary.contains("VERIFY-FAIL")))
    );
    assert_eq!(f.main_state(), main_before);
    assert!(f.worktree_exists(worktree));
    assert!(f.branch_exists(&f.temp_branch(&initiative, "GATE-VERIFY-FAIL")));
}

#[test]
fn gate_pass_writes_real_diff_stat_and_verify_output_into_submission_event() {
    let mut f = GitFixture::new();
    f.write_repo_file("README.md", "# fixture repo\nuncommitted user edit\n");
    let main_before = f.main_state();
    let initiative = f.create_locked_initiative("# 门禁通过证据");
    let package = f.create_package(initiative.id, "GATE-PASS", Some(PASS_VERIFY_CMD));
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    f.write_file(worktree, "feature.txt", "line one\nline two\nline three\n");
    f.commit_all(worktree, "implement feature");

    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "ready for review")
        .expect("gate pass outcome");
    let GateOutcome::Passed {
        work_package,
        evidence,
    } = outcome
    else {
        panic!("clean verified commit must pass: {:?}", outcome.evidence());
    };
    assert_eq!(work_package.status, WorkPackageStatus::InReview);
    assert_eq!(work_package.review_round, 1);
    assert_eq!(work_package.gate_failures, 0);
    assert!(evidence.passed && evidence.clean);
    assert!(!evidence.diff_truncated);
    assert!(evidence.failure_reasons.is_empty());
    assert_eq!(evidence.commit_count, 1);
    assert_eq!(evidence.verify_exit_code, Some(0));
    assert_eq!(evidence.verify_cmd.as_deref(), Some(PASS_VERIFY_CMD));
    assert!(
        evidence.verify_output.contains("VERIFY-OK"),
        "verify output: {:?}",
        evidence.verify_output
    );
    assert!(evidence.verify_output.contains("stdout:"));
    let range = format!("{}..HEAD", initiative.integration_branch);
    let real_stat = f.git(
        worktree,
        &["diff", "--no-ext-diff", "--no-textconv", "--stat", &range],
    );
    assert_eq!(
        evidence.diff_stat, real_stat,
        "diff_stat must be the real git diff --stat output"
    );
    assert!(evidence.diff_stat.contains("feature.txt"));
    assert!(evidence.diff_stat.contains("1 file changed"));
    assert!(evidence.diff_preview.contains("+line one"));
    assert!(evidence.diff_preview.contains("+line three"));

    let submission = latest_event(&f, claimed.id, TimelineEventType::SubmissionReceived);
    assert_eq!(
        submission.payload["diff_stat"].as_str(),
        Some(real_stat.as_str())
    );
    assert_eq!(
        submission.payload["verify_output"].as_str(),
        Some(evidence.verify_output.as_str())
    );
    assert!(
        submission.payload["verify_output"]
            .as_str()
            .expect("verify_output string")
            .contains("VERIFY-OK")
    );
    assert_eq!(submission.payload["passed"].as_bool(), Some(true));
    assert_eq!(submission.payload["clean"].as_bool(), Some(true));
    assert_eq!(submission.payload["verify_exit_code"].as_i64(), Some(0));
    assert_eq!(submission.payload["commit_count"].as_u64(), Some(1));
    assert_eq!(submission.payload["diff_truncated"].as_bool(), Some(false));
    assert_eq!(
        submission.payload["diff_preview"].as_str(),
        Some(evidence.diff_preview.as_str())
    );
    let gate_passed = latest_event(&f, claimed.id, TimelineEventType::GatePassed);
    assert_eq!(gate_passed.payload["review_round"].as_u64(), Some(1));
    assert_eq!(gate_passed.payload["gate_failures"].as_u64(), Some(0));
    assert_eq!(f.main_state(), main_before);
    assert!(f.worktree_exists(worktree));
    assert!(f.branch_exists(&f.temp_branch(&initiative, "GATE-PASS")));
}

#[test]
fn gate_limits_diff_preview_lines_and_verify_output_tail() {
    let limits = GateLimits {
        max_diff_lines: 10,
        max_output_chars: 40,
    };
    let mut f = GitFixture::with_limits(limits);
    let initiative = f.create_locked_initiative("# 门禁证据截断");
    let package = f.create_package(initiative.id, "GATE-TRUNCATE", Some(LONG_VERIFY_CMD));
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    let long_file: String = (1..=30).map(|line| format!("line-{line:02}\n")).collect();
    f.write_file(worktree, "many-lines.txt", &long_file);
    f.commit_all(worktree, "add many lines and long verify output");

    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "truncated evidence")
        .expect("gate pass outcome");
    let GateOutcome::Passed {
        work_package,
        evidence,
    } = outcome
    else {
        panic!("verified clean commit must pass: {:?}", outcome.evidence());
    };
    assert_eq!(work_package.status, WorkPackageStatus::InReview);
    assert!(evidence.passed);
    assert_eq!(
        evidence.diff_preview.lines().count(),
        10,
        "diff preview must be capped at max_diff_lines"
    );
    assert!(evidence.diff_truncated, "more than 10 diff lines exist");
    assert!(evidence.diff_preview.contains("+line-01"));
    assert!(
        !evidence.diff_preview.contains("+line-30"),
        "tail of the diff must be dropped"
    );
    assert!(evidence.diff_stat.contains("many-lines.txt"));
    assert_eq!(evidence.verify_exit_code, Some(0));
    assert!(
        evidence.verify_output.starts_with("...[truncated"),
        "verify output must be clearly marked as truncated: {:?}",
        evidence.verify_output
    );
    assert!(
        evidence.verify_output.contains("WXYZ"),
        "truncation must keep the tail of captured output: {:?}",
        evidence.verify_output
    );
    let submission = latest_event(&f, claimed.id, TimelineEventType::SubmissionReceived);
    assert_eq!(submission.payload["diff_truncated"].as_bool(), Some(true));
    assert_eq!(
        submission.payload["diff_preview"].as_str(),
        Some(evidence.diff_preview.as_str())
    );
    assert_eq!(
        submission.payload["verify_output"].as_str(),
        Some(evidence.verify_output.as_str())
    );
    assert!(
        submission.payload["verify_output"]
            .as_str()
            .expect("verify_output string")
            .contains("...[truncated")
    );
}

#[cfg(windows)]
#[test]
fn windows_verify_cmd_preserves_double_quotes_for_node() {
    let mut f = GitFixture::new();
    let initiative = f.create_locked_initiative("# Windows 引号门禁");
    let verify = r#"node -e "console.log('quoted-verify-ok', JSON.stringify({ok:true}))""#;
    let package = f.create_package(initiative.id, "GATE-QUOTED", Some(verify));
    let claimed = f
        .engine
        .claim_work_package(&mut f.hub, package.id)
        .expect("claim quoted package");
    let worktree = claimed.worktree_path.clone().expect("worktree binding");
    let worktree = Path::new(&worktree);
    f.write_file(worktree, "quoted.txt", "quoted command verification\n");
    f.commit_all(worktree, "implement quoted verify target");

    let outcome = f
        .engine
        .submit_work_package(&mut f.hub, claimed.id, "quoted verify submission")
        .expect("gate returns outcome");
    let GateOutcome::Passed {
        work_package,
        evidence,
    } = outcome
    else {
        panic!(
            "quoted verify_cmd must pass on Windows: {:?}",
            outcome.evidence()
        );
    };
    assert_eq!(work_package.status, WorkPackageStatus::InReview);
    assert!(
        evidence.passed,
        "failure reasons: {:?}",
        evidence.failure_reasons
    );
    assert_eq!(evidence.verify_exit_code, Some(0));
    assert_eq!(evidence.verify_cmd.as_deref(), Some(verify));
    assert!(
        evidence.verify_output.contains("quoted-verify-ok"),
        "node script must really execute: {:?}",
        evidence.verify_output
    );
    assert!(
        evidence.verify_output.contains("{\"ok\":true}"),
        "quotes inside the script must survive cmd.exe: {:?}",
        evidence.verify_output
    );
}

#[test]
fn gate_diff_uses_merge_base_after_sibling_package_merges() {
    let mut f = GitFixture::new();
    let initiative = f.create_locked_initiative("# 三点 diff 并行兄弟包");
    let packages = f.create_packages(
        initiative.id,
        vec![package("DIFF-A", None), package("DIFF-B", None)],
    );
    let a = f
        .engine
        .claim_work_package(&mut f.hub, packages[0].id)
        .expect("claim A");
    let b = f
        .engine
        .claim_work_package(&mut f.hub, packages[1].id)
        .expect("claim B");
    let a_path = f.worktree_path(&initiative, "DIFF-A");
    let b_path = f.worktree_path(&initiative, "DIFF-B");
    f.write_file(&a_path, "only-a.txt", "alpha from A\n");
    f.commit_all(&a_path, "implement A");
    f.write_file(&b_path, "only-b.txt", "beta from B\n");
    f.commit_all(&b_path, "implement B");

    // Sibling B reaches the integration branch first. A's worktree is still
    // rooted at the old merge base and must not report B's file as deleted.
    let gate_b = f
        .engine
        .submit_work_package(&mut f.hub, b.id, "B ready")
        .expect("gate B");
    assert!(
        gate_b.is_passed(),
        "{:?}",
        gate_b.evidence().failure_reasons
    );
    let _ = f.hub.approve_review(b.id, "B approved").unwrap();
    let merged_b = f
        .engine
        .merge_work_package(&mut f.hub, b.id)
        .expect("merge B");
    assert!(matches!(merged_b, MergeOutcome::Merged { .. }));
    assert_eq!(
        f.git_show(&initiative.integration_branch, "only-b.txt"),
        "beta from B\n"
    );

    let outcome_a = f
        .engine
        .submit_work_package(&mut f.hub, a.id, "A ready after sibling merge")
        .expect("gate A");
    let GateOutcome::Passed {
        work_package,
        evidence,
    } = outcome_a
    else {
        panic!(
            "A should pass after sibling merge: {:?}",
            outcome_a.evidence().failure_reasons
        );
    };
    assert_eq!(work_package.status, WorkPackageStatus::InReview);
    assert_eq!(evidence.commit_count, 1);
    assert!(
        evidence.diff_stat.contains("only-a.txt"),
        "own delta missing: {:?}",
        evidence.diff_stat
    );
    assert!(
        !evidence.diff_stat.contains("only-b.txt"),
        "two-dot diff leaked sibling reverse deletion: {:?}",
        evidence.diff_stat
    );
    assert!(
        evidence.diff_preview.contains("+alpha from A"),
        "own preview missing: {:?}",
        evidence.diff_preview
    );
    assert!(
        !evidence.diff_preview.contains("only-b.txt")
            && !evidence.diff_preview.contains("deleted file mode"),
        "preview includes sibling reverse deletion: {:?}",
        evidence.diff_preview
    );
}
