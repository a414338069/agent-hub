mod common;

use agent_hub::*;
use common::*;

#[test]
fn session_chain_is_sequential_and_handoff_saves_versions_and_rotates() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");

    let s1 = t
        .register_session(wp.id, "dsh", "sess-1", Seat::Lead, 1_000)
        .expect("register first session");
    assert_eq!(s1.seq, 1);
    assert_eq!(s1.status, SessionStatus::Active);
    assert_eq!(s1.token_used, 1_000);
    assert_eq!(s1.rounds_in_session, 0);
    assert!(s1.ended_at.is_none());
    let error = t
        .register_session(wp.id, "dsh", "sess-dup", Seat::Lead, 0)
        .unwrap_err();
    assert!(matches!(error, HubError::ActiveSessionExists { .. }));
    let a1 = t
        .register_session(wp.id, "antigravity", "arch-1", Seat::Architect, 500)
        .expect("register architect session");
    assert_eq!(a1.seq, 2);
    assert_eq!(a1.status, SessionStatus::Active);
    assert_eq!(a1.seat, Seat::Architect);
    assert_eq!(t.list_sessions(wp.id).unwrap().len(), 2);
    assert!(t.latest_handoff(wp.id).unwrap().is_none());

    let usage = t
        .update_session_usage(wp.id, "sess-1", 123_456)
        .expect("update token usage");
    assert_eq!(usage.token_used, 123_456);
    let handoff1 = NewHandoff {
        source_session_id: "sess-1".into(),
        progress_summary: "已完成领域模型与迁移".into(),
        changed_files: vec!["src/model.rs".into(), "src/db.rs".into()],
        key_decisions: "单 crate + rusqlite bundled + WAL".into(),
        remaining_risks: "尚需验证熔断恢复".into(),
        next_actions: "补齐集成测试并跑门禁".into(),
    };
    let saved1 = t
        .save_handoff(wp.id, handoff1.clone())
        .expect("save first handoff");
    assert_eq!(saved1.version, 1);
    assert_eq!(saved1.source_session_id, "sess-1");
    assert_eq!(saved1.changed_files, handoff1.changed_files);
    assert_eq!(saved1.progress_summary, handoff1.progress_summary);
    let sessions = t.list_sessions(wp.id).unwrap();
    let stored_s1 = sessions
        .iter()
        .find(|session| session.session_id == "sess-1")
        .unwrap();
    assert_eq!(stored_s1.status, SessionStatus::Rotated);
    assert!(stored_s1.ended_at.is_some());
    assert_eq!(stored_s1.token_used, 123_456);
    assert_eq!(stored_s1.rounds_in_session, 0);
    let stored_a1 = sessions
        .iter()
        .find(|session| session.session_id == "arch-1")
        .unwrap();
    assert_eq!(stored_a1.status, SessionStatus::Active);
    assert!(stored_a1.ended_at.is_none());
    assert_eq!(t.latest_handoff(wp.id).unwrap(), Some(saved1.clone()));
    let error = t
        .save_handoff(wp.id, handoff_from("sess-1", "已轮转会话不能重复归档"))
        .unwrap_err();
    assert!(matches!(error, HubError::SessionNotActive { .. }));
    assert_eq!(t.latest_handoff(wp.id).unwrap(), Some(saved1.clone()));

    let s2 = t
        .register_session(wp.id, "dsh", "sess-2", Seat::Lead, 0)
        .expect("register next session");
    assert_eq!(s2.seq, 3);
    assert_eq!(s2.status, SessionStatus::Active);
    assert_eq!(s2.rounds_in_session, 0);
    let _ = t.submit_work_package(wp.id, "交工单").unwrap();
    let _ = t.record_gate_passed(wp.id, "门禁通过并进入审阅").unwrap();
    let sessions = t.list_sessions(wp.id).unwrap();
    let stored_s2 = sessions
        .iter()
        .find(|session| session.session_id == "sess-2")
        .unwrap();
    assert_eq!(stored_s2.rounds_in_session, 1);
    assert_eq!(stored_s2.status, SessionStatus::Active);
    let stored_s1 = sessions
        .iter()
        .find(|session| session.session_id == "sess-1")
        .unwrap();
    assert_eq!(stored_s1.rounds_in_session, 0);

    let saved2 = t
        .save_handoff(wp.id, handoff_from("sess-2", "已完成首轮推进并进入审阅"))
        .expect("save second handoff");
    assert_eq!(saved2.version, 2);
    assert_eq!(t.latest_handoff(wp.id).unwrap(), Some(saved2.clone()));
    let all = t.list_handoffs(wp.id).unwrap();
    assert_eq!(
        all.iter()
            .map(|handoff| handoff.version)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(all[0], saved1);
    assert_eq!(all[1], saved2);
    let sessions = t.list_sessions(wp.id).unwrap();
    let stored_s2 = sessions
        .iter()
        .find(|session| session.session_id == "sess-2")
        .unwrap();
    assert_eq!(stored_s2.status, SessionStatus::Rotated);
    assert!(stored_s2.ended_at.is_some());
    let stored_a1 = sessions
        .iter()
        .find(|session| session.session_id == "arch-1")
        .unwrap();
    assert_eq!(stored_a1.status, SessionStatus::Active);

    let s3 = t
        .register_session(wp.id, "dsh", "sess-3", Seat::Lead, 0)
        .expect("register third delivery session");
    assert_eq!(s3.seq, 4);
    assert_eq!(s3.status, SessionStatus::Active);
    let events = t.timeline_for_work_package(wp.id).unwrap();
    let saved_events: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == TimelineEventType::HandoffSaved)
        .collect();
    assert_eq!(saved_events.len(), 2);
    assert_eq!(saved_events[0].session_id.as_deref(), Some("sess-1"));
    assert_eq!(saved_events[0].payload["version"], 1);
    assert_eq!(saved_events[1].session_id.as_deref(), Some("sess-2"));
    assert_eq!(saved_events[1].payload["version"], 2);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == TimelineEventType::SessionRegistered)
            .count(),
        4
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == TimelineEventType::SessionRotated)
            .count(),
        2
    );
}

#[test]
fn rotation_thresholds_and_explicit_rotation_are_observed() {
    let config = HubConfig {
        handoff_token_threshold: 500,
        handoff_round_threshold: 2,
        ..HubConfig::default()
    };
    let mut t = TestHub::with_config(config);
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).unwrap();
    let _ = t
        .register_session(wp.id, "dsh", "token-session", Seat::Lead, 499)
        .unwrap();
    assert!(!t.should_rotate_session(wp.id).unwrap());
    let usage = t.update_session_usage(wp.id, "token-session", 500).unwrap();
    assert_eq!(usage.token_used, 500);
    assert!(t.should_rotate_session(wp.id).unwrap());
    let rotated = t.rotate_session(wp.id, "token-session").unwrap();
    assert_eq!(rotated.status, SessionStatus::Rotated);
    assert!(rotated.ended_at.is_some());
    assert!(!t.should_rotate_session(wp.id).unwrap());
    assert!(matches!(
        t.rotate_session(wp.id, "token-session"),
        Err(HubError::SessionNotActive { .. })
    ));
    assert!(matches!(
        t.update_session_usage(wp.id, "token-session", 600),
        Err(HubError::SessionNotActive { .. })
    ));

    let s2 = t
        .register_session(wp.id, "dsh", "round-session", Seat::Lead, 0)
        .unwrap();
    assert_eq!(s2.seq, 2);
    assert_eq!(s2.rounds_in_session, 0);
    let _ = t.submit_work_package(wp.id, "第 1 轮提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "第 1 轮门禁通过").unwrap();
    let sessions = t.list_sessions(wp.id).unwrap();
    let current = sessions
        .iter()
        .find(|session| session.session_id == "round-session")
        .unwrap();
    assert_eq!(current.rounds_in_session, 1);
    assert!(!t.should_rotate_session(wp.id).unwrap());

    let rejected = t.review_reject(wp.id, "继续第 2 轮").unwrap();
    assert_eq!(rejected.status, WorkPackageStatus::InDev);
    assert_eq!(rejected.review_round, 2);
    let _ = t.submit_work_package(wp.id, "第 2 轮提交").unwrap();
    let _ = t.record_gate_passed(wp.id, "第 2 轮门禁通过").unwrap();
    let sessions = t.list_sessions(wp.id).unwrap();
    let current = sessions
        .iter()
        .find(|session| session.session_id == "round-session")
        .unwrap();
    assert_eq!(current.rounds_in_session, 2);
    assert!(t.should_rotate_session(wp.id).unwrap());
}

#[test]
fn execution_error_fails_the_active_lead_session_but_blocked_and_timeout_keep_it_active() {
    for anomaly in [
        AnomalyKind::Error,
        AnomalyKind::Blocked,
        AnomalyKind::Timeout,
    ] {
        let mut t = TestHub::new();
        let (_initiative, package) = create_initiative_with_package(&mut t.hub);
        let wp = t.claim_work_package(package.id).expect("claim");
        let lead_id = format!("lead-{}", anomaly.as_str());
        let arch_id = format!("arch-{}", anomaly.as_str());
        let lead = t
            .register_session(wp.id, "dsh", &lead_id, Seat::Lead, 100)
            .expect("register lead session");
        let arch = t
            .register_session(wp.id, "antigravity", &arch_id, Seat::Architect, 50)
            .expect("register architect session");

        let decision = t
            .report_execution_anomaly(wp.id, anomaly, "执行端异常证据")
            .expect("report anomaly");
        assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
        assert_eq!(
            t.get_work_package(wp.id).unwrap().status,
            WorkPackageStatus::BlockedOnHuman
        );

        let sessions = t.list_sessions(wp.id).unwrap();
        let stored_lead = sessions
            .iter()
            .find(|session| session.session_id == lead.session_id)
            .expect("lead session stays in the chain");
        let stored_arch = sessions
            .iter()
            .find(|session| session.session_id == arch.session_id)
            .expect("architect session stays in the chain");
        assert_eq!(
            stored_arch.status,
            SessionStatus::Active,
            "{anomaly:?} must not touch the architect session"
        );
        assert!(stored_arch.ended_at.is_none());

        if anomaly == AnomalyKind::Error {
            assert_eq!(stored_lead.status, SessionStatus::Failed);
            let ended_at = stored_lead
                .ended_at
                .expect("failed lead session must record ended_at");
            assert!(ended_at >= lead.started_at);
        } else {
            assert_eq!(
                stored_lead.status,
                SessionStatus::Active,
                "{anomaly:?} waits for a human and must keep the lead session ACTIVE"
            );
            assert!(stored_lead.ended_at.is_none());
        }

        let (action, comment) = if anomaly == AnomalyKind::Blocked {
            (ResolutionAction::Directive, "补充批示后继续")
        } else {
            (ResolutionAction::AcceptAdvice, "采纳建议并继续")
        };
        t.resolve_decision(decision.id, action, Some(comment))
            .expect("resolve anomaly decision");
        assert_eq!(
            t.get_work_package(wp.id).unwrap().status,
            WorkPackageStatus::InDev
        );

        let successor = t.register_session(
            wp.id,
            "dsh",
            &format!("successor-{}", anomaly.as_str()),
            Seat::Lead,
            0,
        );
        if anomaly == AnomalyKind::Error {
            let successor = successor.expect("FAILED lead session must release the ACTIVE slot");
            assert_eq!(successor.status, SessionStatus::Active);
            assert_eq!(successor.seq, 3);
        } else {
            assert!(
                matches!(successor, Err(HubError::ActiveSessionExists { .. })),
                "{anomaly:?} kept the old lead ACTIVE and must still block a second ACTIVE lead"
            );
        }
    }
}

#[test]
fn execution_error_without_an_active_lead_session_still_records_the_anomaly() {
    let mut t = TestHub::new();
    let (_initiative, package) = create_initiative_with_package(&mut t.hub);
    let wp = t.claim_work_package(package.id).expect("claim");
    let decision = t
        .report_execution_anomaly(
            wp.id,
            AnomalyKind::Error,
            "an error before any session registered",
        )
        .expect("anomaly without an active lead session");
    assert_eq!(decision.kind, DecisionKind::ExecutionAnomaly);
    assert!(t.list_sessions(wp.id).unwrap().is_empty());
}
