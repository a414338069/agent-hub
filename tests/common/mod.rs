#![allow(dead_code)]

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_hub::*;
use tempfile::TempDir;

pub struct TestHub {
    pub hub: Hub,
    pub path: PathBuf,
    _dir: TempDir,
}

impl TestHub {
    pub fn new() -> Self {
        Self::with_config(HubConfig::default())
    }

    pub fn with_config(config: HubConfig) -> Self {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("agent-hub.sqlite3");
        let hub = Hub::open(&path, config).expect("open hub");
        Self {
            hub,
            path,
            _dir: dir,
        }
    }

    pub fn with_notifier(config: HubConfig, notifier: Arc<dyn Notifier>) -> Self {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join("agent-hub.sqlite3");
        let hub = Hub::open_with_notifier(&path, config, notifier).expect("open hub");
        Self {
            hub,
            path,
            _dir: dir,
        }
    }
}

impl Deref for TestHub {
    type Target = Hub;

    fn deref(&self) -> &Self::Target {
        &self.hub
    }
}

impl DerefMut for TestHub {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.hub
    }
}

#[derive(Default)]
pub struct RecordingNotifier {
    events: Mutex<Vec<TimelineEvent>>,
}

impl RecordingNotifier {
    pub fn recorded(&self) -> Vec<TimelineEvent> {
        self.events.lock().expect("notifier lock").clone()
    }
}

impl Notifier for RecordingNotifier {
    fn notify(&self, event: &TimelineEvent) {
        self.events
            .lock()
            .expect("notifier lock")
            .push(event.clone());
    }
}

pub fn initiative_request() -> NewInitiative {
    NewInitiative::new(
        "Agent Hub 领域内核",
        env!("CARGO_MANIFEST_DIR"),
        "main",
        "# 蓝图 v1\n- 目标：可验证的领域内核\n- 交付席只读",
    )
}

pub fn create_locked_initiative(hub: &mut Hub, blueprint: &str) -> Initiative {
    let mut request = initiative_request();
    request.blueprint_markdown = blueprint.to_owned();
    let initiative = hub.create_initiative(request).expect("create initiative");
    hub.lock_blueprint(initiative.id).expect("lock blueprint")
}

/// Blueprint is locked first, so the single package is created READY_FOR_DEV.
pub fn create_initiative_with_package(hub: &mut Hub) -> (Initiative, WorkPackage) {
    let initiative = create_locked_initiative(hub, "# 蓝图\n用于行为验证");
    let mut package = NewWorkPackage::new("验证领域内核");
    package.description = "只验证 WP-01 领域行为".into();
    package.scope = "agent-hub/src".into();
    package.non_goals = "Git、HTTP、CLI、Web".into();
    let package = hub
        .create_work_packages(initiative.id, vec![package])
        .expect("create package")
        .remove(0);
    (initiative, package)
}

pub fn handoff_from(session_id: &str, summary: &str) -> NewHandoff {
    NewHandoff {
        source_session_id: session_id.to_owned(),
        progress_summary: summary.to_owned(),
        changed_files: vec!["src/hub/delivery.rs".into()],
        key_decisions: "由主人裁决高风险与蓝图修订".into(),
        remaining_risks: "仍需审阅本轮交付".into(),
        next_actions: "读取接力单并继续推进".into(),
    }
}
