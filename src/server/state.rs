use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, broadcast, oneshot, watch};

use super::ApiError;
use crate::config::{ConfigOverrides, RuntimeConfigPatch};
use crate::harness::HarnessEnv;
use crate::runner::{RunnerSettings, RunnerSupervisor, RunnerSupervisorConfig};
use crate::{Decision, Hub, HubConfig, HubError, Notifier, TimelineEvent, git_ops::GitPhaseEngine};

/// Object-safe view of the injected Git phase engine used by the HTTP layer.
/// The blanket impl keeps existing `Arc<LocalGitEngine>` / test fake coercions
/// intact while allowing the production LocalGitEngine async gate fast-path.
pub trait ServerGitEngine: GitPhaseEngine + 'static {
    fn as_any(&self) -> &dyn Any;
}

impl<T> ServerGitEngine for T
where
    T: GitPhaseEngine + 'static,
{
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub type SharedGitEngine = Arc<dyn ServerGitEngine>;

/// One writer + a bounded set of read-only WAL connections.
const READ_POOL_SIZE: usize = 6;

/// How often the background watchdog checks IN_DEV heartbeats. The first tick
/// runs immediately, so a restarted server also sweeps overdue packages.
const STALL_WATCHDOG_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct ServerOptions {
    pub event_capacity: usize,
    pub keep_alive_interval: Duration,
    /// Loopback base URL the server is reachable at; also the exact `Origin`
    /// expected on controlled desktop write requests.
    pub hub_url: String,
    /// Per-process desktop write token. Only embedded desktop mode sets it.
    pub desktop_write_token: Option<String>,
    /// Injected harness environment for tests and `--smoke`; production leaves
    /// this `None` so handlers resolve the host environment on demand.
    pub harness_env: Option<HarnessEnv>,
    /// Effective runtime thresholds resolved from CLI/env/config file. When
    /// `None` (embedded desktop or test defaults), `AppState::open` resolves
    /// the same environment/config sources with built-in defaults as fallback.
    pub hub_config: Option<HubConfig>,
    /// Optional override for the read-only Antigravity brain directory used
    /// when syncing architect token usage. Tests set this to an isolated temp
    /// directory so they never scan the host profile.
    pub antigravity_brain_dir: Option<PathBuf>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            event_capacity: 1024,
            keep_alive_interval: Duration::from_secs(15),
            hub_url: crate::cli::DEFAULT_URL.to_owned(),
            desktop_write_token: None,
            harness_env: None,
            hub_config: None,
            antigravity_brain_dir: None,
        }
    }
}

impl fmt::Debug for ServerOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerOptions")
            .field("event_capacity", &self.event_capacity)
            .field("keep_alive_interval", &self.keep_alive_interval)
            .field("hub_url", &self.hub_url)
            .field(
                "desktop_write_token",
                &self.desktop_write_token.as_ref().map(|_| "<redacted>"),
            )
            .field("harness_env", &self.harness_env)
            .field("hub_config", &self.hub_config)
            .field("antigravity_brain_dir", &self.antigravity_brain_dir)
            .finish()
    }
}

/// `Notifier` implementation backed by a Tokio broadcast channel. The domain
/// calls it only after the surrounding SQLite transaction has committed.
#[derive(Debug)]
pub(crate) struct PublishedEvent {
    pub(crate) event: TimelineEvent,
    /// Serialized once by the notifying thread and shared by every subscriber.
    pub(crate) data: Arc<str>,
}

impl PublishedEvent {
    pub(crate) fn new(event: TimelineEvent) -> Option<Arc<Self>> {
        let data: Arc<str> = Arc::from(serde_json::to_string(&event).ok()?);
        Some(Arc::new(Self { event, data }))
    }
}

/// Ephemeral command pushed over SSE to connected `dsh_bridge` clients to
/// batch-archive or delete DSH sessions belonging to a terminal initiative.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DshSessionsCleanupCommand {
    pub(crate) initiative_id: i64,
    pub(crate) initiative_code: String,
    pub(crate) action: String,
    pub(crate) session_ids: Vec<String>,
    pub(crate) work_package_codes: Vec<String>,
    /// Correlation id echoed by the bridge on `POST /api/dsh-sessions/cleanup-result`.
    pub(crate) request_id: Option<String>,
}

/// Receipt posted back by a connected DSH bridge after it ran a cleanup
/// command. `results` is forwarded to the waiting HTTP caller verbatim so the
/// per-session status/reason shape stays identical to the bridge contract.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub(crate) struct DshSessionsCleanupReceipt {
    pub(crate) request_id: String,
    #[serde(default)]
    pub(crate) initiative_id: Option<i64>,
    #[serde(default)]
    pub(crate) action: String,
    #[serde(default)]
    pub(crate) requested: usize,
    #[serde(default)]
    pub(crate) succeeded: usize,
    #[serde(default)]
    pub(crate) skipped: usize,
    #[serde(default)]
    pub(crate) failed: usize,
    #[serde(default)]
    pub(crate) results: Vec<serde_json::Value>,
}

#[derive(Clone)]
pub struct EventBus {
    sender: broadcast::Sender<Arc<PublishedEvent>>,
    dsh_cleanup: broadcast::Sender<Arc<str>>,
    clients: Arc<SseClientCounts>,
}

/// Client kinds that may open `GET /api/events?client=<kind>`. Missing or
/// unknown values normalize to `Other`; the per-client status object always
/// carries all nine keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseClientKind {
    DshBridge,
    PiBridge,
    CodexBridge,
    ClaudeBridge,
    Dashboard,
    Panel,
    Wait,
    Desktop,
    Other,
}

impl SseClientKind {
    pub const ALL: [Self; 9] = [
        Self::DshBridge,
        Self::PiBridge,
        Self::CodexBridge,
        Self::ClaudeBridge,
        Self::Dashboard,
        Self::Panel,
        Self::Wait,
        Self::Desktop,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DshBridge => "dsh_bridge",
            Self::PiBridge => "pi_bridge",
            Self::CodexBridge => "codex_bridge",
            Self::ClaudeBridge => "claude_bridge",
            Self::Dashboard => "dashboard",
            Self::Panel => "panel",
            Self::Wait => "wait",
            Self::Desktop => "desktop",
            Self::Other => "other",
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|kind| *kind == self)
            .unwrap_or(Self::ALL.len() - 1)
    }

    /// Normalize the optional raw query value. Unrecognized or missing values
    /// are grouped into `other` rather than rejecting the SSE connection.
    pub fn normalize(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::Other;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "dsh_bridge" => Self::DshBridge,
            "pi_bridge" => Self::PiBridge,
            "codex_bridge" => Self::CodexBridge,
            "claude_bridge" => Self::ClaudeBridge,
            "dashboard" => Self::Dashboard,
            "panel" => Self::Panel,
            "wait" => Self::Wait,
            "desktop" => Self::Desktop,
            _ => Self::Other,
        }
    }
}

#[derive(Debug)]
struct SseClientCounts {
    counts: [AtomicUsize; SseClientKind::ALL.len()],
    snapshot: watch::Sender<SubscriberSnapshot>,
}

impl Default for SseClientCounts {
    fn default() -> Self {
        let initial = SubscriberSnapshot {
            sse_subscribers: 0,
            sse_subscribers_by_client: SseClientKind::ALL
                .iter()
                .map(|kind| (kind.as_str(), 0))
                .collect(),
        };
        Self {
            counts: std::array::from_fn(|_| AtomicUsize::new(0)),
            snapshot: watch::channel(initial).0,
        }
    }
}

impl SseClientCounts {
    fn counts_by_client(&self) -> SseClientBreakdown {
        SseClientKind::ALL
            .iter()
            .map(|kind| {
                (
                    kind.as_str(),
                    self.counts[kind.index()].load(Ordering::Acquire),
                )
            })
            .collect()
    }

    fn total(&self) -> usize {
        self.counts
            .iter()
            .map(|counter| counter.load(Ordering::Acquire))
            .sum()
    }

    /// Recompute the nine-kind breakdown, publish it to snapshot watchers and
    /// return it. The total is derived from the same read, so
    /// `sse_subscribers` always equals the sum of `sse_subscribers_by_client`.
    fn publish_snapshot(&self) -> SubscriberSnapshot {
        let sse_subscribers_by_client = self.counts_by_client();
        let snapshot = SubscriberSnapshot {
            sse_subscribers: sse_subscribers_by_client.values().sum(),
            sse_subscribers_by_client,
        };
        let _ = self.snapshot.send_replace(snapshot.clone());
        snapshot
    }
}

/// RAII guard for one per-client SSE subscriber slot. It is moved into the
/// response stream and decrements the matching counter exactly once when the
/// stream finishes or the HTTP client disconnects and the body is dropped.
pub struct SseSubscriberGuard {
    counts: Arc<SseClientCounts>,
    index: usize,
}

impl Drop for SseSubscriberGuard {
    fn drop(&mut self) {
        let counter = &self.counts.counts[self.index];
        let _ = counter.try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_sub(1)
        });
        self.counts.publish_snapshot();
    }
}

/// JSON object returned as `sse_subscribers_by_client`.
pub type SseSubscribersByClient = BTreeMap<&'static str, usize>;

/// Alias for the per-client SSE subscriber breakdown.
pub type SseClientBreakdown = SseSubscribersByClient;

/// Consistent view of live SSE subscribers broadcast as `subscribers_changed`.
/// Field names match the `/api/status` keys.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SubscriberSnapshot {
    pub sse_subscribers: usize,
    pub sse_subscribers_by_client: SseClientBreakdown,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        let (dsh_cleanup, _) = broadcast::channel(32);
        Self {
            sender,
            dsh_cleanup,
            clients: Arc::new(SseClientCounts::default()),
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Arc<PublishedEvent>> {
        self.sender.subscribe()
    }

    pub(crate) fn publish_dsh_cleanup(&self, command: &DshSessionsCleanupCommand) -> usize {
        let Ok(json) = serde_json::to_string(command) else {
            return 0;
        };
        let payload: Arc<str> = Arc::from(json);
        self.dsh_cleanup.send(payload).unwrap_or(0)
    }

    pub(crate) fn subscribe_dsh_cleanup(&self) -> broadcast::Receiver<Arc<str>> {
        self.dsh_cleanup.subscribe()
    }

    /// Subscribe one SSE connection and reserve its per-client slot. The
    /// returned guard must stay alive alongside the receiver/stream.
    pub(crate) fn subscribe_as(
        &self,
        kind: SseClientKind,
    ) -> (SseSubscriberGuard, broadcast::Receiver<Arc<PublishedEvent>>) {
        let index = kind.index();
        self.clients.counts[index].fetch_add(1, Ordering::AcqRel);
        let receiver = self.subscribe();
        self.clients.publish_snapshot();
        (
            SseSubscriberGuard {
                counts: Arc::clone(&self.clients),
                index,
            },
            receiver,
        )
    }

    /// Number of live SSE subscribers across all nine client kinds. It always
    /// equals the sum of [`Self::subscriber_count_by_client`] and the
    /// `sse_subscribers` field of [`Self::subscribe_snapshot`].
    pub fn subscriber_count(&self) -> usize {
        self.clients.total()
    }

    /// Live SSE subscriber count per normalized client kind. All nine keys are
    /// always present, including zero counters.
    pub fn subscriber_count_by_client(&self) -> SseSubscribersByClient {
        self.clients.counts_by_client()
    }

    /// Watch the latest subscriber snapshot published whenever an SSE client
    /// slot is acquired or released.
    pub fn subscribe_snapshot(&self) -> watch::Receiver<SubscriberSnapshot> {
        self.clients.snapshot.subscribe()
    }
}

impl Notifier for EventBus {
    fn notify(&self, event: &TimelineEvent) {
        if let Some(published) = PublishedEvent::new(event.clone()) {
            let _ = self.sender.send(published);
        }
    }
}

struct StateInner {
    hub: Mutex<Hub>,
    reads: Vec<Mutex<Hub>>,
    read_cursor: AtomicUsize,
    events: EventBus,
    git: SharedGitEngine,
    main_merge_cache: Arc<crate::git_ops::MainMergeProbeCache>,
    repo_locks: Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>,
    /// One-shot waiters for `dsh_sessions_cleanup` receipts keyed by
    /// `request_id`; only populated while a request waits with `wait_ms > 0`.
    dsh_cleanup_waiters: Mutex<HashMap<String, oneshot::Sender<DshSessionsCleanupReceipt>>>,
    runners: OnceLock<Arc<RunnerSupervisor>>,
    options: ServerOptions,
    db_path: PathBuf,
}

#[derive(Clone)]
pub struct AppState {
    inner: Arc<StateInner>,
}

impl AppState {
    pub fn open(
        db_path: impl AsRef<std::path::Path>,
        git: SharedGitEngine,
        options: ServerOptions,
    ) -> Result<Self, HubError> {
        let db_path = db_path.as_ref().to_path_buf();
        let events = EventBus::new(options.event_capacity);
        let notifier: Arc<dyn Notifier> = Arc::new(events.clone());
        let config = match options.hub_config.clone() {
            Some(config) => config,
            None => HubConfig::resolve(
                None,
                |key| std::env::var(key).ok(),
                &ConfigOverrides::default(),
            )?,
        };
        config.validate()?;
        let hub = Hub::open_with_notifier(&db_path, config, notifier)?;
        let read_config = hub.config().clone();
        let memory_database = db_path == Path::new(":memory:")
            || db_path.to_string_lossy().starts_with("file::memory:");
        let mut reads = Vec::with_capacity(READ_POOL_SIZE);
        if !memory_database {
            for _ in 0..READ_POOL_SIZE {
                reads.push(Mutex::new(Hub::open_read_only(
                    &db_path,
                    read_config.clone(),
                )?));
            }
        }
        let state = Self {
            inner: Arc::new(StateInner {
                hub: Mutex::new(hub),
                reads,
                read_cursor: AtomicUsize::new(0),
                events,
                git,
                main_merge_cache: Arc::new(crate::git_ops::MainMergeProbeCache::new()),
                repo_locks: Mutex::new(HashMap::new()),
                dsh_cleanup_waiters: Mutex::new(HashMap::new()),
                runners: OnceLock::new(),
                options,
                db_path,
            }),
        };
        state.spawn_stall_watchdog();
        Ok(state)
    }

    /// Start the periodic 25-minute redline sweep. Both `agent-hub serve`
    /// and the embedded desktop runtime build their AppState here, so this one
    /// hook covers both long-running entry points. The task only keeps a Weak
    /// reference: dropping the application state lets it exit without holding
    /// SQLite open past shutdown.
    fn spawn_stall_watchdog(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(&self.inner);
        handle.spawn(async move {
            let mut ticks = tokio::time::interval(STALL_WATCHDOG_INTERVAL);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let state = AppState { inner };
                let outcome =
                    tokio::task::spawn_blocking(move || state.run_stall_watchdog_blocking()).await;
                match outcome {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        eprintln!("stall watchdog sweep failed: {}", error.message);
                    }
                    Err(error) if error.is_cancelled() => break,
                    Err(error) => {
                        eprintln!("stall watchdog task failed: {error}");
                    }
                }
            }
        });
    }

    fn run_stall_watchdog_blocking(&self) -> Result<Vec<Decision>, ApiError> {
        let now = crate::model::now_millis();
        let mut hub = self.hub()?;
        hub.detect_stalled_work_packages(now)
            .map_err(ApiError::from)
    }

    /// Execute exactly one watchdog sweep on this state. Production runs it on
    /// the blocking pool from the periodic task; tests can call it directly to
    /// verify escalation without waiting for the timer.
    pub async fn run_stall_watchdog_once(&self) -> Result<Vec<Decision>, ApiError> {
        self.blocking(move |state| state.run_stall_watchdog_blocking())
            .await
    }

    pub(crate) fn hub(&self) -> Result<MutexGuard<'_, Hub>, ApiError> {
        self.inner
            .hub
            .lock()
            .map_err(|_| ApiError::internal("hub state lock is poisoned"))
    }

    pub(crate) fn git(&self) -> &SharedGitEngine {
        &self.inner.git
    }

    pub(crate) fn main_merge_cache(&self) -> Arc<crate::git_ops::MainMergeProbeCache> {
        Arc::clone(&self.inner.main_merge_cache)
    }

    /// Serialize Git mutations only within the same canonical repository.
    /// Different repos proceed independently, and callers may drop this guard
    /// before awaiting a long mechanical `verify_cmd`.
    pub(crate) async fn acquire_repo_lock(&self, repo_path: &str) -> OwnedMutexGuard<()> {
        let canonical =
            std::fs::canonicalize(repo_path).unwrap_or_else(|_| PathBuf::from(repo_path));
        let bucket = {
            let mut locks = self
                .inner
                .repo_locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            locks
                .entry(canonical)
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        bucket.lock_owned().await
    }

    /// Run synchronous SQLite or Git work on Tokio's blocking pool.
    pub(crate) async fn blocking<T, F>(&self, operation: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(AppState) -> Result<T, ApiError> + Send + 'static,
    {
        let state = self.clone();
        tokio::task::spawn_blocking(move || operation(state))
            .await
            .map_err(|error| ApiError::internal(format!("blocking operation failed: {error}")))?
    }

    /// Short SQLite transaction entirely inside `spawn_blocking`.
    pub(crate) async fn with_hub<T, F>(&self, operation: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Hub) -> Result<T, HubError> + Send + 'static,
    {
        self.blocking(move |state| {
            let mut hub = state.hub()?;
            operation(&mut hub).map_err(ApiError::from)
        })
        .await
    }

    /// Run a read-only query on a dedicated WAL reader. Selection is
    /// round-robin across the pool so independent GETs never queue behind the
    /// writer mutex (or behind each other until all readers are busy).
    pub(crate) async fn with_read<T, F>(&self, operation: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Hub) -> Result<T, HubError> + Send + 'static,
    {
        if self.inner.reads.is_empty() {
            return self.with_hub(move |hub| operation(hub)).await;
        }
        let index = self.inner.read_cursor.fetch_add(1, Ordering::Relaxed) % self.inner.reads.len();
        self.blocking(move |state| {
            let hub = state.inner.reads[index]
                .lock()
                .map_err(|_| ApiError::internal("read state lock is poisoned"))?;
            operation(&hub).map_err(ApiError::from)
        })
        .await
    }

    /// Client kind reported by the embedded desktop monitor. It lets callers
    /// outside the server module, which cannot name `SseClientKind`, register
    /// as a desktop SSE subscriber without widening the server's exports.
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) const DESKTOP_SSE_CLIENT: SseClientKind = SseClientKind::Desktop;

    pub(crate) fn subscribe_as(
        &self,
        kind: SseClientKind,
    ) -> (SseSubscriberGuard, broadcast::Receiver<Arc<PublishedEvent>>) {
        self.inner.events.subscribe_as(kind)
    }

    pub(crate) fn subscribe_snapshot(&self) -> watch::Receiver<SubscriberSnapshot> {
        self.inner.events.subscribe_snapshot()
    }

    pub(crate) fn publish_dsh_cleanup(&self, command: &DshSessionsCleanupCommand) -> usize {
        self.inner.events.publish_dsh_cleanup(command)
    }

    pub(crate) fn subscribe_dsh_cleanup(&self) -> broadcast::Receiver<Arc<str>> {
        self.inner.events.subscribe_dsh_cleanup()
    }

    /// Register the one-shot waiter for a cleanup receipt. The caller must
    /// register *before* publishing the command so an immediate bridge receipt
    /// cannot race ahead of the waiter.
    pub(crate) fn register_dsh_cleanup_waiter(
        &self,
        request_id: String,
    ) -> oneshot::Receiver<DshSessionsCleanupReceipt> {
        let (sender, receiver) = oneshot::channel();
        let mut waiters = self
            .inner
            .dsh_cleanup_waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A duplicate id replaces the stale waiter: dropping the old sender
        // closes its channel so the older request degrades to a timeout
        // instead of consuming a receipt meant for the newer one.
        waiters.insert(request_id, sender);
        receiver
    }

    /// Remove a waiter that stopped waiting (timeout or closed channel) so a
    /// late receipt reports `accepted: false` instead of vanishing silently.
    pub(crate) fn cancel_dsh_cleanup_waiter(&self, request_id: &str) {
        let mut waiters = self
            .inner
            .dsh_cleanup_waiters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        waiters.remove(request_id);
    }

    /// Deliver a bridge receipt to its waiting request. Returns `true` when a
    /// live waiter accepted it, `false` when nobody was waiting (or the
    /// receiver was already dropped); the HTTP layer maps that to
    /// `200 { accepted: false }`.
    pub(crate) fn resolve_dsh_cleanup_waiter(&self, receipt: DshSessionsCleanupReceipt) -> bool {
        let sender = {
            let mut waiters = self
                .inner
                .dsh_cleanup_waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            waiters.remove(&receipt.request_id)
        };
        match sender {
            Some(sender) => sender.send(receipt).is_ok(),
            None => false,
        }
    }

    pub(crate) fn sse_subscribers(&self) -> usize {
        self.inner.events.subscriber_count()
    }

    pub(crate) fn sse_subscribers_by_client(&self) -> SseSubscribersByClient {
        self.inner.events.subscriber_count_by_client()
    }

    pub(crate) fn options(&self) -> &ServerOptions {
        &self.inner.options
    }

    pub(crate) fn antigravity_brain_dir(&self) -> Option<&Path> {
        self.inner.options.antigravity_brain_dir.as_deref()
    }

    /// Persist the runtime-editable handoff thresholds through the writer hub
    /// and refresh every read-pool connection's in-memory config so
    /// `GET /api/config` and `should_rotate` observe the change immediately.
    pub(crate) async fn update_runtime_config(
        &self,
        patch: RuntimeConfigPatch,
    ) -> Result<HubConfig, ApiError> {
        self.blocking(move |state| {
            let config = {
                let mut hub = state.hub()?;
                hub.apply_runtime_config(&patch).map_err(ApiError::from)?
            };
            for read in &state.inner.reads {
                let mut hub = read
                    .lock()
                    .map_err(|_| ApiError::internal("read state lock is poisoned"))?;
                hub.config = config.clone();
            }
            Ok(config)
        })
        .await
    }

    pub(crate) fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// Resolve the harness environment for one request. Injected environments
    /// are cloned and never touch the host; production falls back to
    /// [`HarnessEnv::detect_production`]. Only harness request handlers may call
    /// this.
    pub(crate) fn harness_env(&self, explicit_dsh_home: Option<PathBuf>) -> (HarnessEnv, bool) {
        if let Some(injected) = self.options().harness_env.as_ref() {
            let mut env = injected.clone();
            if explicit_dsh_home.is_some() {
                env.dsh_home = explicit_dsh_home;
            }
            let cli_exists = std::fs::exists(&env.cli_path).unwrap_or(false);
            return (env, cli_exists);
        }
        HarnessEnv::detect_production(
            self.options().hub_url.clone(),
            self.db_path(),
            explicit_dsh_home,
        )
    }

    /// Enable the managed CLI runner supervisor for this state. Called by the
    /// embedded desktop runtime (never in `--smoke` mode); idempotent.
    pub fn start_runners(&self) -> bool {
        self.start_runners_with(RunnerSettings::default())
    }

    /// Same as [`Self::start_runners`] with explicit timings (used by tests
    /// to exercise the real backoff state machine quickly).
    pub fn start_runners_with(&self, settings: RunnerSettings) -> bool {
        if let Some(existing) = self.inner.runners.get() {
            return existing.is_enabled();
        }
        let config = RunnerSupervisorConfig {
            hub_url: self.inner.options.hub_url.clone(),
            db_path: self.inner.db_path.clone(),
            harness_env: self.inner.options.harness_env.clone(),
            settings,
        };
        let supervisor = RunnerSupervisor::start(config);
        let enabled = supervisor.is_enabled();
        let _ = self.inner.runners.set(Arc::new(supervisor));
        enabled
    }

    /// The active managed-runner supervisor, if the host enabled it.
    pub fn runner_supervisor(&self) -> Option<Arc<RunnerSupervisor>> {
        self.inner.runners.get().cloned()
    }

    /// Converge managed runners after seat preferences, harness apply or
    /// harness uninstall changed on disk. No-op when runners are disabled.
    pub async fn reconcile_runners(&self) {
        if let Some(supervisor) = self.runner_supervisor()
            && let Err(error) = supervisor.reconcile().await
        {
            eprintln!("runner supervisor reconcile failed: {error}");
        }
    }

    /// Gracefully stop every managed worker and wait until the whole process
    /// trees are reclaimed. Idempotent; also triggered by the supervisor's
    /// `Drop` when the state is dropped without an explicit call.
    pub async fn shutdown_runners(&self) {
        if let Some(supervisor) = self.runner_supervisor() {
            supervisor.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::{Actor, LocalGitEngine, TimelineEventType};

    #[test]
    fn event_bus_pre_serializes_once_and_shares_the_same_arc_str() {
        let bus = EventBus::new(8);
        let mut first = bus.subscribe();
        let mut second = bus.subscribe();
        let event = TimelineEvent {
            id: 7,
            initiative_id: 1,
            work_package_id: Some(2),
            event_type: TimelineEventType::WorkPackageClaimed,
            actor: Actor::Lead,
            session_id: Some("session-1".into()),
            payload: json!({"code": "WP-1", "title": "共享预序列化事件"}),
            created_at: 1_700_000_000_000,
        };

        bus.notify(&event);

        let a = first.try_recv().expect("first subscriber got the event");
        let b = second.try_recv().expect("second subscriber got the event");
        assert!(Arc::ptr_eq(&a, &b), "the whole published frame is shared");
        assert!(Arc::ptr_eq(&a.data, &b.data), "the JSON buffer is shared");
        assert_eq!(a.data.as_ref(), serde_json::to_string(&event).unwrap());
        assert_eq!(a.event, event);
    }

    #[test]
    fn event_bus_client_counts_follow_raii_guards_and_normalization() {
        let bus = EventBus::new(8);
        let empty = bus.subscriber_count_by_client();
        assert_eq!(
            empty.len(),
            9,
            "all nine client kinds must always be present"
        );
        for kind in SseClientKind::ALL {
            assert_eq!(empty.get(kind.as_str()), Some(&0));
            assert_eq!(
                SseClientKind::normalize(Some(kind.as_str())),
                kind,
                "canonical client kind must normalize to itself"
            );
        }
        assert_eq!(SseClientKind::normalize(None), SseClientKind::Other);
        assert_eq!(
            SseClientKind::normalize(Some(" DSH_BRIDGE ")),
            SseClientKind::DshBridge
        );
        assert_eq!(
            SseClientKind::normalize(Some(" PI_BRIDGE ")),
            SseClientKind::PiBridge
        );
        assert_eq!(SseClientKind::PiBridge.as_str(), "pi_bridge");
        assert_eq!(
            SseClientKind::normalize(Some(" CODEX_BRIDGE ")),
            SseClientKind::CodexBridge
        );
        assert_eq!(SseClientKind::CodexBridge.as_str(), "codex_bridge");
        assert_eq!(
            SseClientKind::normalize(Some("claude_bridge")),
            SseClientKind::ClaudeBridge
        );
        assert_eq!(SseClientKind::ClaudeBridge.as_str(), "claude_bridge");
        assert_eq!(
            SseClientKind::normalize(Some("mystery-client")),
            SseClientKind::Other
        );
        assert_eq!(bus.subscriber_count(), 0);

        let (bridge_guard, bridge_receiver) = bus.subscribe_as(SseClientKind::DshBridge);
        let (dashboard_guard, dashboard_receiver) = bus.subscribe_as(SseClientKind::Dashboard);
        let (unknown_guard, unknown_receiver) =
            bus.subscribe_as(SseClientKind::normalize(Some("mystery-client")));
        assert_eq!(bus.subscriber_count(), 3);
        let counts = bus.subscriber_count_by_client();
        assert_eq!(counts["dsh_bridge"], 1);
        assert_eq!(counts["dashboard"], 1);
        assert_eq!(counts["other"], 1);
        for unused in [
            "panel",
            "wait",
            "desktop",
            "pi_bridge",
            "codex_bridge",
            "claude_bridge",
        ] {
            assert_eq!(counts[unused], 0, "{unused} must stay zero");
        }
        assert_eq!(counts.values().sum::<usize>(), 3);

        drop(bridge_guard);
        drop(bridge_receiver);
        assert_eq!(bus.subscriber_count(), 2);
        assert_eq!(bus.subscriber_count_by_client()["dsh_bridge"], 0);
        assert_eq!(bus.subscriber_count_by_client()["dashboard"], 1);

        drop(dashboard_guard);
        drop(dashboard_receiver);
        drop(unknown_guard);
        drop(unknown_receiver);
        assert_eq!(bus.subscriber_count(), 0);
        let after = bus.subscriber_count_by_client();
        assert_eq!(after.len(), 9);
        assert!(after.values().all(|count| *count == 0), "{after:?}");
    }

    #[test]
    fn codex_and_claude_bridge_clients_are_tracked_separately() {
        let bus = EventBus::new(8);
        let (codex_guard, codex_receiver) = bus.subscribe_as(SseClientKind::CodexBridge);
        let (claude_guard, claude_receiver) = bus.subscribe_as(SseClientKind::ClaudeBridge);
        let counts = bus.subscriber_count_by_client();
        assert_eq!(counts.len(), 9);
        assert_eq!(counts["codex_bridge"], 1);
        assert_eq!(counts["claude_bridge"], 1);
        assert_eq!(counts["dsh_bridge"], 0);
        assert_eq!(counts["pi_bridge"], 0);
        assert_eq!(bus.subscriber_count(), 2);
        assert_eq!(
            SseClientKind::normalize(Some("codex_bridge")),
            SseClientKind::CodexBridge
        );
        assert_eq!(
            SseClientKind::normalize(Some("claude_bridge")),
            SseClientKind::ClaudeBridge
        );

        drop(codex_guard);
        drop(codex_receiver);
        assert_eq!(bus.subscriber_count(), 1);
        assert_eq!(bus.subscriber_count_by_client()["codex_bridge"], 0);
        assert_eq!(bus.subscriber_count_by_client()["claude_bridge"], 1);

        drop(claude_guard);
        drop(claude_receiver);
        assert_eq!(bus.subscriber_count(), 0);
        assert!(
            bus.subscriber_count_by_client()
                .values()
                .all(|count| *count == 0)
        );
    }

    #[test]
    fn pi_bridge_client_is_tracked_separately_from_dsh_bridge() {
        let bus = EventBus::new(8);
        let (pi_guard, pi_receiver) = bus.subscribe_as(SseClientKind::PiBridge);
        let counts = bus.subscriber_count_by_client();
        assert_eq!(counts.len(), 9);
        assert_eq!(counts["pi_bridge"], 1);
        assert_eq!(counts["dsh_bridge"], 0);
        assert_eq!(counts["codex_bridge"], 0);
        assert_eq!(counts["claude_bridge"], 0);
        assert_eq!(counts["other"], 0);
        assert_eq!(bus.subscriber_count(), 1);
        assert_eq!(
            SseClientKind::normalize(Some("pi_bridge")),
            SseClientKind::PiBridge
        );

        drop(pi_guard);
        drop(pi_receiver);
        assert_eq!(bus.subscriber_count(), 0);
        assert_eq!(bus.subscriber_count_by_client()["pi_bridge"], 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn subscriber_snapshot_tracks_connect_and_disconnect() {
        let bus = EventBus::new(8);
        let mut snapshots = bus.subscribe_snapshot();

        let initial = snapshots.borrow_and_update().clone();
        assert_eq!(initial.sse_subscribers, 0);
        assert_eq!(initial.sse_subscribers_by_client.len(), 9);
        assert!(
            initial
                .sse_subscribers_by_client
                .values()
                .all(|count| *count == 0),
            "{initial:?}"
        );
        assert_eq!(bus.subscriber_count(), initial.sse_subscribers);

        // Uncategorized broadcast receivers must not affect per-client counts
        // or publish snapshot updates.
        let plain = bus.subscribe();
        assert_eq!(bus.subscriber_count(), 0);
        assert!(
            !snapshots
                .has_changed()
                .expect("snapshot sender stays alive while the bus exists")
        );
        drop(plain);

        let (bridge_guard, bridge_receiver) = bus.subscribe_as(SseClientKind::DshBridge);
        snapshots
            .changed()
            .await
            .expect("snapshot sender stays alive while the bus exists");
        let connected = snapshots.borrow_and_update().clone();
        assert_eq!(connected.sse_subscribers, 1);
        assert_eq!(connected.sse_subscribers_by_client["dsh_bridge"], 1);
        for unused in [
            "pi_bridge",
            "codex_bridge",
            "claude_bridge",
            "dashboard",
            "panel",
            "wait",
            "desktop",
            "other",
        ] {
            assert_eq!(
                connected.sse_subscribers_by_client[unused], 0,
                "{unused} must stay zero"
            );
        }
        assert_eq!(
            connected.sse_subscribers,
            connected.sse_subscribers_by_client.values().sum::<usize>()
        );
        assert_eq!(bus.subscriber_count(), connected.sse_subscribers);
        assert_eq!(
            bus.subscriber_count_by_client(),
            connected.sse_subscribers_by_client
        );

        drop(bridge_guard);
        snapshots
            .changed()
            .await
            .expect("snapshot sender stays alive while the bus exists");
        let disconnected = snapshots.borrow_and_update().clone();
        assert_eq!(disconnected.sse_subscribers, 0);
        assert!(
            disconnected
                .sse_subscribers_by_client
                .values()
                .all(|count| *count == 0),
            "{disconnected:?}"
        );
        assert_eq!(bus.subscriber_count(), disconnected.sse_subscribers);
        assert_eq!(
            disconnected.sse_subscribers,
            disconnected
                .sse_subscribers_by_client
                .values()
                .sum::<usize>()
        );
        drop(bridge_receiver);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_pool_bypasses_a_blocked_writer_mutex() {
        let directory = tempfile::tempdir().expect("tempdir");
        let state = AppState::open(
            directory.path().join("pool.sqlite3"),
            Arc::new(LocalGitEngine::new(directory.path().join("worktrees"))),
            ServerOptions::default(),
        )
        .expect("open app state");
        assert_eq!(state.inner.reads.len(), READ_POOL_SIZE);

        let writer_running = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&writer_running);
        let writer_state = state.clone();
        let holding_writer = tokio::spawn(async move {
            writer_state
                .with_hub(move |hub| {
                    flag.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(600));
                    hub.status_summary()
                })
                .await
        });
        while !writer_running.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let started = Instant::now();
        let summary = state
            .with_read(|hub| hub.status_summary())
            .await
            .expect("read summary while writer is busy");
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "read waited for the writer lock: {:?}",
            started.elapsed()
        );
        assert_eq!(summary.storage.schema_version, 7);
        holding_writer
            .await
            .expect("join writer")
            .expect("writer operation");
    }
}
