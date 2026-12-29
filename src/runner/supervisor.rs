//! Seat-driven supervisor for managed CLI bridge workers.
//!
//! One background manager task serializes every state transition: it starts
//! runners selected in `SeatPrefs.tech_leads`, stops them when deselected,
//! paused or uninstalled, restarts them on runtime-parameter changes, and
//! applies `2s -> 5s -> 15s` backoff before tripping a circuit breaker after
//! five consecutive failures.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::harness::adapters::{load_prefs, save_prefs};
use crate::harness::{HarnessEnv, HarnessId, RunnerConfig, SeatPrefs};

use super::child::{ChildExit, ManagedChild, SpawnRequest};
use super::logbuf::{DEFAULT_LOG_CAPACITY, LogBuffer, RunnerLogEntry};
use super::path::effective_path;
use super::registry::{
    RUNNER_IDS, bridge_worker_candidates, is_runner, runner_cli_name, runner_cli_path,
};

const RUNNER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);

/// Tunable supervisor timings. Production uses the blueprint defaults
/// (`2s -> 5s -> 15s`, 5 consecutive failures, 5s graceful stop, 100 log
/// lines); tests inject shorter values to cover the same state machine fast.
#[derive(Debug, Clone)]
pub struct RunnerSettings {
    pub backoff: [Duration; 3],
    pub stable_after: Duration,
    pub max_failures: u32,
    pub stop_grace: Duration,
    pub force_kill_wait: Duration,
    pub log_capacity: usize,
}

impl Default for RunnerSettings {
    fn default() -> Self {
        Self {
            backoff: [
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(15),
            ],
            stable_after: Duration::from_secs(30),
            max_failures: 5,
            stop_grace: Duration::from_secs(5),
            force_kill_wait: Duration::from_secs(2),
            log_capacity: DEFAULT_LOG_CAPACITY,
        }
    }
}

/// Inputs used to build a supervisor inside [`crate::server::AppState`].
#[derive(Clone)]
pub struct RunnerSupervisorConfig {
    pub hub_url: String,
    pub db_path: PathBuf,
    /// Injected environment for tests and `--smoke`; production resolves the
    /// host environment lazily when a managed runner is actually configured.
    pub harness_env: Option<HarnessEnv>,
    pub settings: RunnerSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerState {
    Running,
    Stopped,
    Paused,
    MissingPrereq,
    MissingBridge,
    Crashed,
}

impl RunnerState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Paused => "paused",
            Self::MissingPrereq => "missing_prereq",
            Self::MissingBridge => "missing_bridge",
            Self::Crashed => "crashed",
        }
    }
}

/// Values actually handed to a managed worker at launch time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunnerEffectiveConfig {
    pub hub_url: String,
    pub model: Option<String>,
    pub thinking_effort: Option<String>,
    pub permission_mode: Option<String>,
    pub paused: bool,
    /// Whether the runner is currently listed in `SeatPrefs.tech_leads`.
    pub selected: bool,
    pub node_path: Option<PathBuf>,
    pub cli_path: Option<PathBuf>,
    /// Resolved bridge worker path, or the primary expected location when the
    /// bridge has not been released yet.
    pub bridge_worker: Option<PathBuf>,
    /// Effective `PATH` exported to the worker.
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerInfo {
    pub id: HarnessId,
    pub label: String,
    pub status: RunnerState,
    pub pid: Option<u32>,
    pub restart_count: u32,
    pub last_error: Option<String>,
    pub recent_logs_count: usize,
    pub effective_config: RunnerEffectiveConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnersStatusPayload {
    pub enabled: bool,
    pub hub_url: String,
    pub runners: Vec<RunnerInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerLogsPayload {
    pub id: HarnessId,
    pub label: String,
    pub status: RunnerState,
    pub capacity: usize,
    pub count: usize,
    pub logs: Vec<RunnerLogEntry>,
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("unknown managed runner: {0}")]
    UnknownRunner(String),
    #[error("managed runner supervisor is disabled in this mode")]
    Disabled,
    #[error("managed runner supervisor is no longer running")]
    Closed,
    #[error("cannot persist runner preferences: {0}")]
    Config(String),
}

pub(crate) enum RunnerEvent {
    Exited {
        id: HarnessId,
        generation: u64,
        exit: ChildExit,
    },
    BackoffElapsed {
        id: HarnessId,
        generation: u64,
    },
}

enum SupervisorCommand {
    Status {
        reply: oneshot::Sender<RunnersStatusPayload>,
    },
    Logs {
        id: HarnessId,
        reply: oneshot::Sender<Result<RunnerLogsPayload, RunnerError>>,
    },
    Restart {
        id: HarnessId,
        reply: oneshot::Sender<Result<RunnerInfo, RunnerError>>,
    },
    Toggle {
        id: HarnessId,
        reply: oneshot::Sender<Result<RunnerInfo, RunnerError>>,
    },
    Reconcile {
        reply: Option<oneshot::Sender<()>>,
    },
    Shutdown {
        reply: Option<oneshot::Sender<()>>,
    },
}

struct SupervisorInner {
    hub_url: String,
    tx: Option<mpsc::UnboundedSender<SupervisorCommand>>,
}

impl Drop for SupervisorInner {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // Fire-and-forget: the manager drains queued commands and stops
            // every child before exiting even when nobody awaits the cleanup.
            let _ = tx.send(SupervisorCommand::Shutdown { reply: None });
        }
    }
}

/// Cloneable handle used by the HTTP layer and desktop lifecycle.
#[derive(Clone)]
pub struct RunnerSupervisor {
    inner: Arc<SupervisorInner>,
}

impl RunnerSupervisor {
    /// Spawn the background manager and schedule the initial reconciliation.
    /// Without a Tokio runtime context the returned handle stays disabled.
    pub fn start(config: RunnerSupervisorConfig) -> Self {
        let hub_url = config.hub_url.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Self {
                inner: Arc::new(SupervisorInner { hub_url, tx: None }),
            };
        };
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let provider = match config.harness_env.clone() {
            Some(env) => EnvProvider::Fixed(env),
            None => EnvProvider::Production {
                hub_url: config.hub_url.clone(),
                db_path: config.db_path.clone(),
            },
        };
        let manager = Manager::new(config, provider, event_tx, event_rx);
        handle.spawn(async move {
            let mut manager = manager;
            manager.reconcile().await;
            manager.run(command_rx).await;
        });
        Self {
            inner: Arc::new(SupervisorInner {
                hub_url,
                tx: Some(command_tx),
            }),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.tx.is_some()
    }

    /// Status payload returned when the supervisor is disabled (`--smoke`,
    /// plain CLI serve, or tests that never enabled it).
    pub fn disabled_status(hub_url: &str) -> RunnersStatusPayload {
        RunnersStatusPayload {
            enabled: false,
            hub_url: hub_url.to_owned(),
            runners: RUNNER_IDS
                .iter()
                .map(|id| {
                    RunnerInfo {
                        id: *id,
                        label: id.label().to_owned(),
                        status: RunnerState::Stopped,
                        pid: None,
                        restart_count: 0,
                        last_error: None,
                        recent_logs_count: 0,
                        effective_config: RunnerEffectiveConfig {
                            hub_url: hub_url.to_owned(),
                            ..RunnerEffectiveConfig::default()
                        },
                    }
                })
                .collect(),
        }
    }

    pub fn disabled_logs(id: HarnessId) -> RunnerLogsPayload {
        RunnerLogsPayload {
            id,
            label: id.label().to_owned(),
            status: RunnerState::Stopped,
            capacity: DEFAULT_LOG_CAPACITY,
            count: 0,
            logs: Vec::new(),
        }
    }

    fn sender(&self) -> Result<&mpsc::UnboundedSender<SupervisorCommand>, RunnerError> {
        self.inner.tx.as_ref().ok_or(RunnerError::Disabled)
    }

    pub async fn status(&self) -> Result<RunnersStatusPayload, RunnerError> {
        let Some(tx) = self.inner.tx.as_ref() else {
            return Ok(Self::disabled_status(&self.inner.hub_url));
        };
        let (reply, response) = oneshot::channel();
        tx.send(SupervisorCommand::Status { reply })
            .map_err(|_| RunnerError::Closed)?;
        response.await.map_err(|_| RunnerError::Closed)
    }

    pub async fn logs(&self, id: HarnessId) -> Result<RunnerLogsPayload, RunnerError> {
        if !is_runner(id) {
            return Err(RunnerError::UnknownRunner(id.as_str().to_owned()));
        }
        let Some(tx) = self.inner.tx.as_ref() else {
            return Ok(Self::disabled_logs(id));
        };
        let (reply, response) = oneshot::channel();
        tx.send(SupervisorCommand::Logs { id, reply })
            .map_err(|_| RunnerError::Closed)?;
        response.await.map_err(|_| RunnerError::Closed)?
    }

    pub async fn restart(&self, id: HarnessId) -> Result<RunnerInfo, RunnerError> {
        if !is_runner(id) {
            return Err(RunnerError::UnknownRunner(id.as_str().to_owned()));
        }
        let tx = self.sender()?;
        let (reply, response) = oneshot::channel();
        tx.send(SupervisorCommand::Restart { id, reply })
            .map_err(|_| RunnerError::Closed)?;
        response.await.map_err(|_| RunnerError::Closed)?
    }

    pub async fn toggle(&self, id: HarnessId) -> Result<RunnerInfo, RunnerError> {
        if !is_runner(id) {
            return Err(RunnerError::UnknownRunner(id.as_str().to_owned()));
        }
        let tx = self.sender()?;
        let (reply, response) = oneshot::channel();
        tx.send(SupervisorCommand::Toggle { id, reply })
            .map_err(|_| RunnerError::Closed)?;
        response.await.map_err(|_| RunnerError::Closed)?
    }

    /// Re-read seat preferences, prerequisites and runtime parameters and
    /// converge every managed runner to its desired state.
    pub async fn reconcile(&self) -> Result<(), RunnerError> {
        let Some(tx) = self.inner.tx.as_ref() else {
            return Ok(());
        };
        let (reply, response) = oneshot::channel();
        tx.send(SupervisorCommand::Reconcile {
            reply: Some(reply),
        })
        .map_err(|_| RunnerError::Closed)?;
        response.await.map_err(|_| RunnerError::Closed)
    }

    /// Gracefully stop every managed worker and wait until all of them (and
    /// their process trees) are reclaimed. Idempotent.
    pub async fn shutdown(&self) {
        let Some(tx) = self.inner.tx.as_ref() else {
            return;
        };
        let (reply, response) = oneshot::channel();
        if tx
            .send(SupervisorCommand::Shutdown {
                reply: Some(reply),
            })
            .is_ok()
        {
            let _ = tokio::time::timeout(RUNNER_SHUTDOWN_TIMEOUT, response).await;
        }
    }
}

enum EnvProvider {
    Fixed(HarnessEnv),
    Production { hub_url: String, db_path: PathBuf },
}

impl EnvProvider {
    fn prefs_path(&self) -> PathBuf {
        match self {
            Self::Fixed(env) => env.prefs_path.clone(),
            Self::Production { db_path, .. } => HarnessEnv::prefs_path_for(db_path),
        }
    }

    /// Full environment with the persisted directory overrides applied.
    fn resolve_env(&self) -> HarnessEnv {
        let prefs = load_prefs(&self.prefs_path());
        let mut env = match self {
            Self::Fixed(env) => env.clone(),
            Self::Production { hub_url, db_path } => {
                HarnessEnv::detect_production(hub_url.clone(), db_path, None).0
            }
        };
        apply_prefs_overrides(&mut env, &prefs);
        env
    }
}

fn apply_prefs_overrides(env: &mut HarnessEnv, prefs: &SeatPrefs) {
    if let Some(dir) = prefs.pi_agent_dir.clone() {
        env.pi_agent_dir = dir;
    }
    if let Some(dir) = prefs.codex_home.clone() {
        env.codex_home = dir;
    }
    if let Some(dir) = prefs.claude_config_dir.clone() {
        env.claude_config_dir = dir;
        env.claude_config_dir_custom = true;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchPlan {
    node: PathBuf,
    worker: PathBuf,
    cli_path: PathBuf,
    /// Path of the `agent-hub` CLI used for the lead MCP server in bridges.
    agent_hub_cli: PathBuf,
    model: Option<String>,
    thinking_effort: Option<String>,
    permission_mode: Option<String>,
    hub_url: String,
    path: OsString,
    cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Prereq {
    Ready,
    MissingPrereq(String),
    MissingBridge(String),
}

struct RunnerSlot {
    id: HarnessId,
    logs: Arc<Mutex<LogBuffer>>,
    child: Option<ManagedChild>,
    generation: u64,
    started_at: Option<Instant>,
    /// Plan used to launch the currently running child.
    launch: Option<LaunchPlan>,
    /// Plan derived from the latest seat preferences and environment.
    plan: Option<LaunchPlan>,
    /// Last plan observed during reconciliation, used to detect config edits.
    last_plan: Option<LaunchPlan>,
    effective: RunnerEffectiveConfig,
    selected: bool,
    paused: bool,
    prereq: Prereq,
    failure_count: u32,
    restart_count: u32,
    spawn_attempts: u32,
    crashed: bool,
    backoff_pending: bool,
    last_error: Option<String>,
}

impl RunnerSlot {
    fn new(id: HarnessId, hub_url: &str, log_capacity: usize) -> Self {
        Self {
            id,
            logs: Arc::new(Mutex::new(LogBuffer::new(log_capacity))),
            child: None,
            generation: 0,
            started_at: None,
            launch: None,
            plan: None,
            last_plan: None,
            effective: RunnerEffectiveConfig {
                hub_url: hub_url.to_owned(),
                ..RunnerEffectiveConfig::default()
            },
            selected: false,
            paused: false,
            prereq: Prereq::MissingPrereq("runner is not configured".to_owned()),
            failure_count: 0,
            restart_count: 0,
            spawn_attempts: 0,
            crashed: false,
            backoff_pending: false,
            last_error: None,
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self.prereq, Prereq::Ready) && self.plan.is_some()
    }
}

fn index_of(id: HarnessId) -> Option<usize> {
    RUNNER_IDS.iter().position(|candidate| *candidate == id)
}

struct Manager {
    settings: RunnerSettings,
    hub_url: String,
    provider: EnvProvider,
    slots: Vec<RunnerSlot>,
    events_tx: mpsc::UnboundedSender<RunnerEvent>,
    events_rx: mpsc::UnboundedReceiver<RunnerEvent>,
    buffered: VecDeque<RunnerEvent>,
}

impl Manager {
    fn new(
        config: RunnerSupervisorConfig,
        provider: EnvProvider,
        events_tx: mpsc::UnboundedSender<RunnerEvent>,
        events_rx: mpsc::UnboundedReceiver<RunnerEvent>,
    ) -> Self {
        let hub_url = config.hub_url;
        let slots = RUNNER_IDS
            .iter()
            .map(|id| RunnerSlot::new(*id, &hub_url, config.settings.log_capacity))
            .collect();
        Self {
            settings: config.settings,
            hub_url,
            provider,
            slots,
            events_tx,
            events_rx,
            buffered: VecDeque::new(),
        }
    }

    fn evaluate(&mut self) {
        let prefs = load_prefs(&self.provider.prefs_path());
        let tech_leads = prefs.effective_tech_leads();
        let needs_env =
            tech_leads.iter().any(|id| is_runner(*id)) || !prefs.runner_configs.is_empty();
        let env = if needs_env {
            Some(self.provider.resolve_env())
        } else {
            None
        };
        let path = env.as_ref().map(effective_path);
        let path_display = path.as_ref().map(|p| p.to_string_lossy().into_owned());

        for slot in &mut self.slots {
            let config = prefs
                .runner_configs
                .get(&slot.id)
                .cloned()
                .unwrap_or_default();
            let selected = tech_leads.contains(&slot.id);
            let paused = config.paused;
            let (node, cli, expected_bridge, prereq, plan) = match (&env, &path) {
                (Some(env), Some(path)) => {
                    let node = env.node_path.clone().filter(|candidate| candidate.is_file());
                    let cli =
                        runner_cli_path(env, slot.id).filter(|candidate| candidate.is_file());
                    let candidates = bridge_worker_candidates(env, slot.id);
                    let bridge = candidates
                        .iter()
                        .find(|candidate| candidate.is_file())
                        .cloned();
                    let expected_bridge = bridge.clone().or_else(|| candidates.first().cloned());
                    let prereq = if bridge.is_none() {
                        let location = expected_bridge
                            .as_ref()
                            .map(|candidate| format!(" (expected at {})", candidate.display()))
                            .unwrap_or_default();
                        Prereq::MissingBridge(format!(
                            "{} bridge worker has not been released{location}",
                            slot.id.label()
                        ))
                    } else if node.is_none() {
                        Prereq::MissingPrereq(format!(
                            "node executable was not found for managed runner {}",
                            slot.id.as_str()
                        ))
                    } else if cli.is_none() {
                        Prereq::MissingPrereq(format!(
                            "{} CLI executable was not found for managed runner {}",
                            runner_cli_name(slot.id),
                            slot.id.as_str()
                        ))
                    } else {
                        Prereq::Ready
                    };
                    let plan = if matches!(&prereq, Prereq::Ready) {
                        match (&node, &cli, &bridge) {
                            (Some(node), Some(cli), Some(bridge)) => Some(LaunchPlan {
                                node: node.clone(),
                                worker: bridge.clone(),
                                cli_path: cli.clone(),
                                agent_hub_cli: env.cli_path.clone(),
                                model: config.model.clone(),
                                thinking_effort: config.thinking_effort.clone(),
                                permission_mode: config.permission_mode.clone(),
                                hub_url: self.hub_url.clone(),
                                path: path.clone(),
                                // Never run from inside the released bridge
                                // directory: on Windows an open current directory
                                // handle would block harness uninstall from
                                // removing the extension tree.
                                cwd: Some(env.home_dir.clone()),
                            }),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    (node, cli, expected_bridge, prereq, plan)
                }
                _ => (
                    None,
                    None,
                    None,
                    Prereq::MissingPrereq("runner is not configured".to_owned()),
                    None,
                ),
            };
            slot.selected = selected;
            slot.paused = paused;
            slot.effective = RunnerEffectiveConfig {
                hub_url: self.hub_url.clone(),
                model: config.model,
                thinking_effort: config.thinking_effort,
                permission_mode: config.permission_mode,
                paused,
                selected,
                node_path: node,
                cli_path: cli,
                bridge_worker: expected_bridge,
                path: path_display.clone(),
            };
            slot.prereq = prereq;
            slot.plan = plan;
        }
    }

    fn reset_if_plan_changed(&mut self, idx: usize) {
        let plan = self.slots[idx].plan.clone();
        if self.slots[idx].last_plan == plan {
            return;
        }
        let slot = &mut self.slots[idx];
        slot.last_plan = plan;
        slot.failure_count = 0;
        slot.crashed = false;
        if slot.backoff_pending {
            slot.backoff_pending = false;
            slot.generation = slot.generation.wrapping_add(1);
        }
    }

    async fn reconcile(&mut self) {
        self.evaluate();
        for idx in 0..self.slots.len() {
            self.reset_if_plan_changed(idx);
        }
        for idx in 0..self.slots.len() {
            self.apply_desired(idx).await;
        }
    }

    async fn apply_desired(&mut self, idx: usize) {
        let should_run = {
            let slot = &self.slots[idx];
            slot.selected && !slot.paused && slot.is_ready()
        };
        if !should_run {
            if self.slots[idx].child.is_some() {
                self.stop_child(idx).await;
            }
            let slot = &mut self.slots[idx];
            slot.generation = slot.generation.wrapping_add(1);
            slot.backoff_pending = false;
            slot.crashed = false;
            slot.failure_count = 0;
            slot.launch = None;
            return;
        }
        if self.slots[idx].child.is_some() {
            let needs_restart = {
                let slot = &self.slots[idx];
                slot.launch.as_ref() != slot.plan.as_ref()
            };
            if !needs_restart {
                return;
            }
            self.stop_child(idx).await;
        }
        let (crashed, backoff_pending) = {
            let slot = &self.slots[idx];
            (slot.crashed, slot.backoff_pending)
        };
        if crashed || backoff_pending {
            return;
        }
        self.start_child(idx).await;
    }

    async fn start_child(&mut self, idx: usize) {
        let id = self.slots[idx].id;
        let plan = {
            let slot = &self.slots[idx];
            if !(slot.selected && !slot.paused && !slot.crashed) || !slot.is_ready() {
                return;
            }
            match slot.plan.clone() {
                Some(plan) => plan,
                None => return,
            }
        };
        let generation = {
            let slot = &mut self.slots[idx];
            slot.generation = slot.generation.wrapping_add(1);
            slot.backoff_pending = false;
            if slot.spawn_attempts > 0 {
                slot.restart_count = slot.restart_count.saturating_add(1);
            }
            slot.spawn_attempts = slot.spawn_attempts.saturating_add(1);
            slot.generation
        };
        let args: Vec<OsString> = vec![
            plan.worker.clone().into_os_string(),
            OsString::from("--base-url"),
            OsString::from(plan.hub_url.clone()),
        ];
        let envs = build_worker_envs(id, &plan);
        let result = ManagedChild::spawn(SpawnRequest {
            id,
            generation,
            program: &plan.node,
            args: &args,
            envs: &envs,
            cwd: plan.cwd.as_deref(),
            logs: self.slots[idx].logs.clone(),
            events: self.events_tx.clone(),
        })
        .await;
        match result {
            Ok(child) => {
                let slot = &mut self.slots[idx];
                slot.child = Some(child);
                slot.started_at = Some(Instant::now());
                slot.launch = Some(plan);
                slot.last_error = None;
                slot.backoff_pending = false;
            }
            Err(error) => {
                let max_failures = self.settings.max_failures.max(1);
                let backoff = self.settings.backoff;
                let (delay, timer_generation) = {
                    let slot = &mut self.slots[idx];
                    slot.failure_count = slot.failure_count.saturating_add(1);
                    let failure_count = slot.failure_count;
                    slot.last_error = Some(format!("failed to start managed runner: {error}"));
                    if failure_count >= max_failures {
                        slot.crashed = true;
                        slot.backoff_pending = false;
                        slot.last_error = Some(format!(
                            "circuit breaker tripped after {failure_count} consecutive failures; last error: failed to start managed runner: {error}"
                        ));
                        (None, slot.generation)
                    } else {
                        slot.backoff_pending = true;
                        slot.generation = slot.generation.wrapping_add(1);
                        let index =
                            ((failure_count - 1) as usize).min(backoff.len().saturating_sub(1));
                        let delay = backoff
                            .get(index)
                            .copied()
                            .unwrap_or(Duration::from_secs(15));
                        (Some(delay), slot.generation)
                    }
                };
                if let Some(delay) = delay {
                    self.schedule_backoff(id, timer_generation, delay);
                }
            }
        }
    }

    fn schedule_backoff(&self, id: HarnessId, generation: u64, delay: Duration) {
        let events = self.events_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = events.send(RunnerEvent::BackoffElapsed { id, generation });
        });
    }

    async fn stop_child(&mut self, idx: usize) {
        let Some(mut child) = self.slots[idx].child.take() else {
            return;
        };
        let generation = self.slots[idx].generation;
        self.slots[idx].started_at = None;
        self.slots[idx].launch = None;
        child.graceful_stop();
        let exited = self
            .await_child_exit(idx, generation, self.settings.stop_grace)
            .await;
        if !exited {
            child.force_kill();
            let _ = self
                .await_child_exit(idx, generation, self.settings.force_kill_wait)
                .await;
        }
        // Dropping the handle sweeps any descendant that outlived the leader
        // (Unix SIGKILL to the group / Windows Job Object close).
        drop(child);
        let slot = &mut self.slots[idx];
        slot.generation = slot.generation.wrapping_add(1);
    }

    async fn await_child_exit(&mut self, idx: usize, generation: u64, timeout: Duration) -> bool {
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            let event = if let Some(event) = self.buffered.pop_front() {
                Some(event)
            } else {
                tokio::select! {
                    _ = &mut deadline => return false,
                    event = self.events_rx.recv() => event,
                }
            };
            match event {
                Some(RunnerEvent::Exited {
                    id,
                    generation: event_generation,
                    ..
                }) if id == self.slots[idx].id && event_generation == generation => return true,
                Some(other) => self.buffered.push_back(other),
                None => return false,
            }
        }
    }

    async fn handle_event(&mut self, event: RunnerEvent) {
        match event {
            RunnerEvent::Exited {
                id,
                generation,
                exit,
            } => self.handle_exit(id, generation, exit).await,
            RunnerEvent::BackoffElapsed { id, generation } => {
                self.handle_backoff(id, generation).await
            }
        }
    }

    async fn handle_exit(&mut self, id: HarnessId, generation: u64, exit: ChildExit) {
        let Some(idx) = index_of(id) else {
            return;
        };
        let matches_current = {
            let slot = &self.slots[idx];
            slot.child.is_some() && slot.generation == generation
        };
        if !matches_current {
            return;
        }
        // Closing the process handle reclaims any lingering descendants
        // before the failure is counted.
        let child = self.slots[idx].child.take();
        drop(child);
        let stable_after = self.settings.stable_after;
        let max_failures = self.settings.max_failures.max(1);
        let backoff = self.settings.backoff;
        let now = Instant::now();
        let slot = &mut self.slots[idx];
        let elapsed = slot
            .started_at
            .take()
            .map(|started| now.saturating_duration_since(started))
            .unwrap_or_default();
        slot.launch = None;
        if elapsed >= stable_after {
            slot.failure_count = 0;
        }
        slot.failure_count = slot.failure_count.saturating_add(1);
        let failure_count = slot.failure_count;
        slot.last_error = Some(format!("runner exited unexpectedly ({})", exit.detail));
        if failure_count >= max_failures {
            slot.crashed = true;
            slot.backoff_pending = false;
            slot.last_error = Some(format!(
                "circuit breaker tripped after {failure_count} consecutive failures; last error: runner exited unexpectedly ({})",
                exit.detail
            ));
        } else {
            slot.backoff_pending = true;
            slot.generation = slot.generation.wrapping_add(1);
            let timer_generation = slot.generation;
            let index = ((failure_count - 1) as usize).min(backoff.len().saturating_sub(1));
            let delay = backoff
                .get(index)
                .copied()
                .unwrap_or(Duration::from_secs(15));
            self.schedule_backoff(id, timer_generation, delay);
        }
    }

    async fn handle_backoff(&mut self, id: HarnessId, generation: u64) {
        let Some(idx) = index_of(id) else {
            return;
        };
        let (valid, should_run) = {
            let slot = &self.slots[idx];
            (
                slot.generation == generation
                    && slot.backoff_pending
                    && slot.child.is_none()
                    && !slot.crashed,
                slot.selected && !slot.paused && slot.is_ready(),
            )
        };
        if !valid {
            return;
        }
        self.slots[idx].backoff_pending = false;
        if should_run {
            self.start_child(idx).await;
        }
    }

    async fn restart(&mut self, id: HarnessId) -> Result<RunnerInfo, RunnerError> {
        let idx =
            index_of(id).ok_or_else(|| RunnerError::UnknownRunner(id.as_str().to_owned()))?;
        self.evaluate();
        {
            let slot = &mut self.slots[idx];
            slot.failure_count = 0;
            slot.crashed = false;
            slot.backoff_pending = false;
            slot.last_error = None;
            slot.last_plan = slot.plan.clone();
        }
        if self.slots[idx].child.is_some() {
            self.stop_child(idx).await;
        } else {
            self.slots[idx].generation = self.slots[idx].generation.wrapping_add(1);
        }
        let should_run = {
            let slot = &self.slots[idx];
            slot.selected && !slot.paused && slot.is_ready()
        };
        if should_run {
            self.start_child(idx).await;
        }
        Ok(self.info(idx))
    }

    async fn toggle(&mut self, id: HarnessId) -> Result<RunnerInfo, RunnerError> {
        let idx =
            index_of(id).ok_or_else(|| RunnerError::UnknownRunner(id.as_str().to_owned()))?;
        let env = self.provider.resolve_env();
        let mut prefs = load_prefs(&env.prefs_path);
        let paused = {
            let config = prefs
                .runner_configs
                .entry(id)
                .or_insert_with(RunnerConfig::default);
            config.paused = !config.paused;
            config.paused
        };
        save_prefs(&env.prefs_path, &prefs)
            .map_err(|error| RunnerError::Config(error.to_string()))?;
        self.evaluate();
        {
            let slot = &mut self.slots[idx];
            slot.failure_count = 0;
            slot.crashed = false;
            slot.backoff_pending = false;
            slot.last_plan = slot.plan.clone();
        }
        if paused {
            if self.slots[idx].child.is_some() {
                self.stop_child(idx).await;
            } else {
                self.slots[idx].generation = self.slots[idx].generation.wrapping_add(1);
            }
        } else {
            self.slots[idx].generation = self.slots[idx].generation.wrapping_add(1);
            let should_run = {
                let slot = &self.slots[idx];
                slot.selected && slot.is_ready() && slot.child.is_none()
            };
            if should_run {
                self.start_child(idx).await;
            }
        }
        Ok(self.info(idx))
    }

    async fn shutdown(&mut self) {
        for idx in 0..self.slots.len() {
            if self.slots[idx].child.is_some() {
                self.stop_child(idx).await;
            }
            let slot = &mut self.slots[idx];
            slot.backoff_pending = false;
            slot.generation = slot.generation.wrapping_add(1);
        }
    }

    fn info(&self, idx: usize) -> RunnerInfo {
        let slot = &self.slots[idx];
        let status = if slot.child.is_some() {
            RunnerState::Running
        } else if slot.paused {
            RunnerState::Paused
        } else if !slot.selected {
            RunnerState::Stopped
        } else {
            match &slot.prereq {
                Prereq::MissingPrereq(_) => RunnerState::MissingPrereq,
                Prereq::MissingBridge(_) => RunnerState::MissingBridge,
                Prereq::Ready => {
                    if slot.crashed {
                        RunnerState::Crashed
                    } else {
                        RunnerState::Stopped
                    }
                }
            }
        };
        let prereq_error = if slot.selected && !slot.paused {
            match &slot.prereq {
                Prereq::MissingPrereq(reason) | Prereq::MissingBridge(reason) => {
                    Some(reason.clone())
                }
                Prereq::Ready => None,
            }
        } else {
            None
        };
        RunnerInfo {
            id: slot.id,
            label: slot.id.label().to_owned(),
            status,
            pid: slot.child.as_ref().map(ManagedChild::pid),
            restart_count: slot.restart_count,
            last_error: slot.last_error.clone().or(prereq_error),
            recent_logs_count: slot.logs.lock().map(|logs| logs.len()).unwrap_or(0),
            effective_config: slot.effective.clone(),
        }
    }

    fn status_payload(&self) -> RunnersStatusPayload {
        RunnersStatusPayload {
            enabled: true,
            hub_url: self.hub_url.clone(),
            runners: (0..self.slots.len()).map(|idx| self.info(idx)).collect(),
        }
    }

    fn logs_payload(&self, id: HarnessId) -> Result<RunnerLogsPayload, RunnerError> {
        let idx =
            index_of(id).ok_or_else(|| RunnerError::UnknownRunner(id.as_str().to_owned()))?;
        let info = self.info(idx);
        let logs = self.slots[idx]
            .logs
            .lock()
            .map(|buffer| buffer.entries())
            .unwrap_or_default();
        Ok(RunnerLogsPayload {
            id,
            label: id.label().to_owned(),
            status: info.status,
            capacity: self.settings.log_capacity,
            count: logs.len(),
            logs,
        })
    }

    async fn handle_command(&mut self, command: SupervisorCommand) -> bool {
        match command {
            SupervisorCommand::Status { reply } => {
                let _ = reply.send(self.status_payload());
                false
            }
            SupervisorCommand::Logs { id, reply } => {
                let result = self.logs_payload(id);
                let _ = reply.send(result);
                false
            }
            SupervisorCommand::Restart { id, reply } => {
                let result = self.restart(id).await;
                let _ = reply.send(result);
                false
            }
            SupervisorCommand::Toggle { id, reply } => {
                let result = self.toggle(id).await;
                let _ = reply.send(result);
                false
            }
            SupervisorCommand::Reconcile { reply } => {
                self.reconcile().await;
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
                false
            }
            SupervisorCommand::Shutdown { reply } => {
                self.shutdown().await;
                if let Some(reply) = reply {
                    let _ = reply.send(());
                }
                true
            }
        }
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<SupervisorCommand>) {
        loop {
            if let Some(event) = self.buffered.pop_front() {
                self.handle_event(event).await;
                continue;
            }
            tokio::select! {
                biased;
                command = commands.recv() => {
                    match command {
                        Some(command) => {
                            if self.handle_command(command).await {
                                break;
                            }
                        }
                        None => {
                            self.shutdown().await;
                            break;
                        }
                    }
                }
                event = self.events_rx.recv() => {
                    if let Some(event) = event {
                        self.handle_event(event).await;
                    }
                }
            }
        }
    }
}

fn build_worker_envs(id: HarnessId, plan: &LaunchPlan) -> Vec<(String, String)> {
    let mut envs = vec![
        (
            "AGENT_HUB_BASE_URL".to_owned(),
            plan.hub_url.clone(),
        ),
        ("AGENT_HUB_MANAGED_BY_HUB".to_owned(), "1".to_owned()),
        ("AGENT_HUB_RUNNER_ID".to_owned(), id.as_str().to_owned()),
        (
            "AGENT_HUB_CLI_PATH".to_owned(),
            plan.agent_hub_cli.to_string_lossy().into_owned(),
        ),
        (
            "PATH".to_owned(),
            plan.path.to_string_lossy().into_owned(),
        ),
    ];
    if let Some(model) = &plan.model {
        envs.push(("AGENT_HUB_MODEL".to_owned(), model.clone()));
        if id == HarnessId::PiAgent {
            envs.push(("AGENT_HUB_PI_MODEL".to_owned(), model.clone()));
        }
        if id == HarnessId::CodexCli {
            envs.push(("AGENT_HUB_CODEX_MODEL".to_owned(), model.clone()));
        }
        if id == HarnessId::ClaudeCode {
            envs.push(("AGENT_HUB_CLAUDE_MODEL".to_owned(), model.clone()));
        }
    }
    if let Some(thinking) = &plan.thinking_effort {
        envs.push(("AGENT_HUB_THINKING_EFFORT".to_owned(), thinking.clone()));
        if id == HarnessId::PiAgent {
            envs.push(("AGENT_HUB_PI_THINKING".to_owned(), thinking.clone()));
        }
        if id == HarnessId::CodexCli {
            envs.push(("AGENT_HUB_CODEX_THINKING".to_owned(), thinking.clone()));
        }
        if id == HarnessId::ClaudeCode {
            envs.push(("AGENT_HUB_CLAUDE_THINKING".to_owned(), thinking.clone()));
        }
    }
    if let Some(mode) = &plan.permission_mode {
        envs.push(("AGENT_HUB_PERMISSION_MODE".to_owned(), mode.clone()));
        if id == HarnessId::CodexCli {
            envs.push(("AGENT_HUB_CODEX_SANDBOX_MODE".to_owned(), mode.clone()));
        }
        if id == HarnessId::ClaudeCode {
            envs.push(("AGENT_HUB_CLAUDE_PERMISSION_MODE".to_owned(), mode.clone()));
        }
    }
    if id == HarnessId::PiAgent {
        envs.push((
            "AGENT_HUB_PI_CMD".to_owned(),
            plan.cli_path.to_string_lossy().into_owned(),
        ));
    }
    if id == HarnessId::CodexCli {
        envs.push((
            "AGENT_HUB_CODEX_CMD".to_owned(),
            plan.cli_path.to_string_lossy().into_owned(),
        ));
    }
    if id == HarnessId::ClaudeCode {
        envs.push((
            "AGENT_HUB_CLAUDE_CMD".to_owned(),
            plan.cli_path.to_string_lossy().into_owned(),
        ));
    }
    envs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_match_the_locked_blueprint() {
        let settings = RunnerSettings::default();
        assert_eq!(
            settings.backoff,
            [
                Duration::from_secs(2),
                Duration::from_secs(5),
                Duration::from_secs(15)
            ]
        );
        assert_eq!(settings.max_failures, 5);
        assert_eq!(settings.stop_grace, Duration::from_secs(5));
        assert_eq!(settings.log_capacity, 100);
        assert_eq!(settings.stable_after, Duration::from_secs(30));
    }

    #[test]
    fn disabled_status_lists_all_three_registered_runners_as_stopped() {
        let payload = RunnerSupervisor::disabled_status("http://127.0.0.1:7788");
        assert!(!payload.enabled);
        assert_eq!(payload.runners.len(), 3);
        for runner in &payload.runners {
            assert_eq!(runner.status, RunnerState::Stopped);
            assert_eq!(runner.pid, None);
            assert_eq!(runner.restart_count, 0);
            assert_eq!(runner.effective_config.hub_url, "http://127.0.0.1:7788");
        }
        let ids: Vec<HarnessId> = payload.runners.iter().map(|runner| runner.id).collect();
        assert_eq!(ids, RUNNER_IDS.to_vec());
    }

    #[test]
    fn managed_env_carries_base_url_model_thinking_and_permission() {
        let plan = LaunchPlan {
            node: PathBuf::from("/tools/node"),
            worker: PathBuf::from("/extension/worker.mjs"),
            cli_path: PathBuf::from("/tools/pi"),
            agent_hub_cli: PathBuf::from("/cli/agent-hub"),
            model: Some("provider/model-x".to_owned()),
            thinking_effort: Some("high".to_owned()),
            permission_mode: Some("workspace-write".to_owned()),
            hub_url: "http://127.0.0.1:7788".to_owned(),
            path: OsString::from("/tools:/usr/bin"),
            cwd: Some(PathBuf::from("/extension")),
        };
        let envs = build_worker_envs(HarnessId::PiAgent, &plan);
        let get = |key: &str| {
            envs.iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(get("AGENT_HUB_BASE_URL"), Some("http://127.0.0.1:7788"));
        assert_eq!(get("AGENT_HUB_MANAGED_BY_HUB"), Some("1"));
        assert_eq!(get("AGENT_HUB_RUNNER_ID"), Some("pi_agent"));
        assert_eq!(get("AGENT_HUB_CLI_PATH"), Some("/cli/agent-hub"));
        assert_eq!(get("PATH"), Some("/tools:/usr/bin"));
        assert_eq!(get("AGENT_HUB_MODEL"), Some("provider/model-x"));
        assert_eq!(get("AGENT_HUB_PI_MODEL"), Some("provider/model-x"));
        assert_eq!(get("AGENT_HUB_THINKING_EFFORT"), Some("high"));
        assert_eq!(get("AGENT_HUB_PI_THINKING"), Some("high"));
        assert_eq!(get("AGENT_HUB_PERMISSION_MODE"), Some("workspace-write"));
        assert_eq!(get("AGENT_HUB_PI_CMD"), Some("/tools/pi"));
        // Pi/Codex/Claude specific variables never leak across runners.
        assert!(
            !envs.iter().any(|(name, _)| name.starts_with("AGENT_HUB_CODEX_")
                || name.starts_with("AGENT_HUB_CLAUDE_")),
            "Pi worker must not receive Codex/Claude-specific env: {envs:?}"
        );
        // Model/thinking only become Codex-specific when launching the Codex bridge.
        let codex_envs = build_worker_envs(HarnessId::CodexCli, &plan);
        let codex_get = |key: &str| {
            codex_envs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert!(
            !codex_envs
                .iter()
                .any(|(name, _)| name == "AGENT_HUB_PI_MODEL")
        );
        assert_eq!(codex_get("AGENT_HUB_CODEX_MODEL"), Some("provider/model-x"));
        assert_eq!(codex_get("AGENT_HUB_CODEX_THINKING"), Some("high"));
        assert_eq!(
            codex_get("AGENT_HUB_CODEX_SANDBOX_MODE"),
            Some("workspace-write")
        );
        assert_eq!(codex_get("AGENT_HUB_CODEX_CMD"), Some("/tools/pi"));
        assert_eq!(codex_get("AGENT_HUB_CLI_PATH"), Some("/cli/agent-hub"));
        assert!(
            !codex_envs
                .iter()
                .any(|(name, _)| name.starts_with("AGENT_HUB_PI_")
                    || name.starts_with("AGENT_HUB_CLAUDE_")),
            "Codex worker must not receive Pi/Claude-specific env: {codex_envs:?}"
        );
        // Claude Code receives the generic plus Claude-specific variables only.
        let claude_envs = build_worker_envs(HarnessId::ClaudeCode, &plan);
        let claude_get = |key: &str| {
            claude_envs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(claude_get("AGENT_HUB_BASE_URL"), Some("http://127.0.0.1:7788"));
        assert_eq!(claude_get("AGENT_HUB_MANAGED_BY_HUB"), Some("1"));
        assert_eq!(claude_get("AGENT_HUB_RUNNER_ID"), Some("claude_code"));
        assert_eq!(claude_get("AGENT_HUB_CLI_PATH"), Some("/cli/agent-hub"));
        assert_eq!(claude_get("AGENT_HUB_MODEL"), Some("provider/model-x"));
        assert_eq!(
            claude_get("AGENT_HUB_CLAUDE_MODEL"),
            Some("provider/model-x")
        );
        assert_eq!(claude_get("AGENT_HUB_THINKING_EFFORT"), Some("high"));
        assert_eq!(claude_get("AGENT_HUB_CLAUDE_THINKING"), Some("high"));
        assert_eq!(
            claude_get("AGENT_HUB_PERMISSION_MODE"),
            Some("workspace-write")
        );
        assert_eq!(
            claude_get("AGENT_HUB_CLAUDE_PERMISSION_MODE"),
            Some("workspace-write")
        );
        assert_eq!(claude_get("AGENT_HUB_CLAUDE_CMD"), Some("/tools/pi"));
        assert!(
            !claude_envs
                .iter()
                .any(|(name, _)| name.starts_with("AGENT_HUB_PI_")
                    || name.starts_with("AGENT_HUB_CODEX_")),
            "Claude worker must not receive Pi/Codex-specific env: {claude_envs:?}"
        );
    }
}
