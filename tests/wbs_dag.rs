mod common;

use agent_hub::*;
use common::*;

fn pkg(code: &str, deps: &[&str]) -> NewWorkPackage {
    let mut package = NewWorkPackage::coded(code, format!("工作包 {code}"));
    package.depends_on = deps.iter().map(|dep| (*dep).to_owned()).collect();
    package
}

fn by_code<'a>(packages: &'a [WorkPackage], code: &str) -> &'a WorkPackage {
    packages
        .iter()
        .find(|package| package.code == code)
        .unwrap_or_else(|| panic!("missing package {code}"))
}

fn finish_from_ready(hub: &mut Hub, work_package_id: i64) {
    hub.claim_work_package(work_package_id)
        .expect("claim for completion");
    hub.submit_work_package(work_package_id, "提交实现")
        .expect("submit");
    hub.record_gate_passed(work_package_id, "机械门禁通过")
        .expect("gate pass");
    hub.approve_review(work_package_id, "审阅通过")
        .expect("review approved");
    hub.complete_merge(work_package_id).expect("merge done");
}

#[test]
fn self_two_node_and_three_node_cycles_are_rejected_atomically() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# DAG 环校验");

    let error = t
        .create_work_packages(initiative.id, vec![pkg("SELF", &["SELF"])])
        .unwrap_err();
    assert!(matches!(error, HubError::DagCycle { .. }));
    assert!(t.list_work_packages(initiative.id).unwrap().is_empty());

    let error = t
        .create_work_packages(
            initiative.id,
            vec![
                pkg("TWO-A", &["TWO-B"]),
                pkg("TWO-B", &["TWO-A"]),
                pkg("TWO-LEAF", &[]),
            ],
        )
        .unwrap_err();
    assert!(matches!(error, HubError::DagCycle { .. }));
    assert!(t.list_work_packages(initiative.id).unwrap().is_empty());

    let error = t
        .create_work_packages(
            initiative.id,
            vec![
                pkg("THREE-A", &["THREE-B"]),
                pkg("THREE-B", &["THREE-C"]),
                pkg("THREE-C", &["THREE-A"]),
            ],
        )
        .unwrap_err();
    assert!(matches!(error, HubError::DagCycle { .. }));
    assert!(t.list_work_packages(initiative.id).unwrap().is_empty());

    // Failed transactions must not consume auto codes or leak edges.
    let leaf = t
        .create_work_packages(initiative.id, vec![NewWorkPackage::new("回滚后正常建包")])
        .expect("valid package")
        .remove(0);
    assert_eq!(leaf.code, "WP-001");
}

#[test]
fn auto_codes_reserve_explicit_codes_later_in_the_same_batch() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# 编码预留");
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::new("自动编码在前"),
                NewWorkPackage::coded("WP-001", "显式编码在后"),
            ],
        )
        .expect("batch order must not change validity");
    assert_eq!(packages[0].code, "WP-002");
    assert_eq!(packages[1].code, "WP-001");
    assert!(
        packages
            .iter()
            .all(|package| package.status == WorkPackageStatus::ReadyForDev)
    );

    let error = t
        .create_work_packages(
            initiative.id,
            vec![
                NewWorkPackage::new("自动编码"),
                NewWorkPackage::coded("WP-001", "重复显式编码"),
            ],
        )
        .unwrap_err();
    assert!(matches!(error, HubError::DuplicateCode(code) if code == "WP-001"));
    assert_eq!(t.list_work_packages(initiative.id).unwrap().len(), 2);
}

#[test]
fn draft_batch_is_scheduled_when_the_blueprint_locks() {
    let mut t = TestHub::new();
    let initiative = t
        .create_initiative(initiative_request())
        .expect("create initiative");
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![pkg("DRAFT-ROOT", &[]), pkg("DRAFT-CHILD", &["DRAFT-ROOT"])],
        )
        .expect("create drafts");
    assert!(
        packages
            .iter()
            .all(|package| package.status == WorkPackageStatus::Draft)
    );
    let _ = t.lock_blueprint(initiative.id).expect("lock blueprint");
    let root = t.get_work_package(packages[0].id).unwrap();
    let child = t.get_work_package(packages[1].id).unwrap();
    assert_eq!(root.status, WorkPackageStatus::ReadyForDev);
    assert_eq!(child.status, WorkPackageStatus::BlockedByDep);
    assert!(matches!(
        t.claim_work_package(child.id),
        Err(HubError::InvalidTransition {
            from: WorkPackageStatus::BlockedByDep,
            ..
        })
    ));
}

#[test]
fn cross_initiative_unknown_and_duplicate_dependencies_roll_back_the_batch() {
    let mut t = TestHub::new();
    let initiative_a = create_locked_initiative(&mut t.hub, "# 需求单 A");
    t.create_work_packages(initiative_a.id, vec![pkg("EXT-A", &[])])
        .expect("external prerequisite");
    let initiative_b = create_locked_initiative(&mut t.hub, "# 需求单 B");

    let error = t
        .create_work_packages(
            initiative_b.id,
            vec![pkg("B-VALID", &[]), pkg("B-CROSS", &["EXT-A"])],
        )
        .unwrap_err();
    assert!(matches!(
        error,
        HubError::CrossInitiativeDependency {
            package_code,
            dependency_code,
        } if package_code == "B-CROSS" && dependency_code == "EXT-A"
    ));
    assert!(t.list_work_packages(initiative_b.id).unwrap().is_empty());

    let error = t
        .create_work_packages(
            initiative_b.id,
            vec![
                pkg("B-MISSING-HOST", &[]),
                pkg("B-UNKNOWN", &["NO-SUCH-WP"]),
            ],
        )
        .unwrap_err();
    assert!(matches!(
        error,
        HubError::UnknownDependency {
            package_code,
            dependency_code,
        } if package_code == "B-UNKNOWN" && dependency_code == "NO-SUCH-WP"
    ));
    assert!(t.list_work_packages(initiative_b.id).unwrap().is_empty());

    let error = t
        .create_work_packages(initiative_b.id, vec![pkg("DUP", &[]), pkg("DUP", &[])])
        .unwrap_err();
    assert!(matches!(error, HubError::DuplicateCode(code) if code == "DUP"));
    assert!(t.list_work_packages(initiative_b.id).unwrap().is_empty());
}

#[test]
fn downstream_stays_blocked_until_every_upstream_is_done_then_auto_unlocks() {
    let mut t = TestHub::new();
    let initiative = create_locked_initiative(&mut t.hub, "# DAG 解锁");
    let packages = t
        .create_work_packages(
            initiative.id,
            vec![
                pkg("A", &[]),
                pkg("B", &["A"]),
                pkg("C", &["A", "B"]),
                pkg("D", &[]),
                pkg("E", &["D"]),
            ],
        )
        .expect("create DAG");
    let status = |hub: &Hub, code: &str| {
        hub.get_work_package(by_code(&packages, code).id)
            .expect("load package")
            .status
    };
    assert_eq!(status(&t.hub, "A"), WorkPackageStatus::ReadyForDev);
    assert_eq!(status(&t.hub, "B"), WorkPackageStatus::BlockedByDep);
    assert_eq!(status(&t.hub, "C"), WorkPackageStatus::BlockedByDep);
    assert_eq!(status(&t.hub, "D"), WorkPackageStatus::ReadyForDev);
    assert_eq!(status(&t.hub, "E"), WorkPackageStatus::BlockedByDep);
    assert_eq!(by_code(&packages, "C").depends_on, vec!["A", "B"]);
    assert_eq!(by_code(&packages, "E").depends_on, vec!["D"]);

    let a_id = by_code(&packages, "A").id;
    let b_id = by_code(&packages, "B").id;
    let c_id = by_code(&packages, "C").id;
    let d_id = by_code(&packages, "D").id;
    let e_id = by_code(&packages, "E").id;

    // Claimed, gated, reviewed and merging are not DONE and must not unlock.
    let _ = t.claim_work_package(a_id).expect("claim A");
    assert_eq!(status(&t.hub, "B"), WorkPackageStatus::BlockedByDep);
    let _ = t.submit_work_package(a_id, "A 提交").expect("submit A");
    let _ = t.record_gate_passed(a_id, "A 门禁通过").expect("gate A");
    assert_eq!(status(&t.hub, "B"), WorkPackageStatus::BlockedByDep);
    let _ = t.approve_review(a_id, "A 审阅通过").expect("approve A");
    assert_eq!(status(&t.hub, "B"), WorkPackageStatus::BlockedByDep);
    let a_done = t.complete_merge(a_id).expect("A merge done");
    assert_eq!(a_done.status, WorkPackageStatus::Done);
    assert_eq!(status(&t.hub, "B"), WorkPackageStatus::ReadyForDev);
    assert_eq!(status(&t.hub, "C"), WorkPackageStatus::BlockedByDep);
    assert_eq!(status(&t.hub, "E"), WorkPackageStatus::BlockedByDep);

    finish_from_ready(&mut t.hub, b_id);
    assert_eq!(status(&t.hub, "C"), WorkPackageStatus::ReadyForDev);
    assert_eq!(status(&t.hub, "E"), WorkPackageStatus::BlockedByDep);

    finish_from_ready(&mut t.hub, d_id);
    assert_eq!(status(&t.hub, "E"), WorkPackageStatus::ReadyForDev);

    finish_from_ready(&mut t.hub, c_id);
    finish_from_ready(&mut t.hub, e_id);
    for package in t.list_work_packages(initiative.id).unwrap() {
        assert_eq!(package.status, WorkPackageStatus::Done);
    }
}
