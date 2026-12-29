//! Embedded HTTP service or attachment to an existing local Agent Hub.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::harness::HarnessEnv;
use crate::server::{AppState, ServerOptions, SharedGitEngine};
use crate::{LocalGitEngine, server::router};

use super::config::DesktopConfig;

/// Bursts of state-affecting events share one snapshot refresh in this window.
const SNAPSHOT_COALESCE_DELAY: Duration = Duration::from_millis(250);

/// `RuntimeSnapshot` only carries pause state plus the two decision tiers, so
/// every other timeline event would just cause a redundant `/api/status` query.
fn is_critical_snapshot_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "decision_created"
            | "decision_resolved"
            | "decision_escalated_to_human"
            | "initiative_paused"
            | "initiative_resumed"
    )
}

fn is_critical_sse_event(data: &str) -> bool {
    serde_json::from_str::<Value>(data)
        .ok()
        .and_then(|event| {
            event
                .get("event_type")
                .and_then(Value::as_str)
                .map(is_critical_snapshot_event)
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceMode {
    Embedded,
    Attached,
}

impl ServiceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Attached => "attached",
        }
    }

    pub const fn is_attached(self) -> bool {
        matches!(self, Self::Attached)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RuntimeSnapshot {
    pub globally_paused: bool,
    /// OPEN decisions that need the owner's verdict (`owner_tier == HUMAN`).
    pub open_human_decisions: u32,
    /// OPEN technical decisions the architect is handling on its own.
    pub open_architect_decisions: u32,
}

pub type SnapshotCallback = Arc<dyn Fn(RuntimeSnapshot) + Send + Sync + 'static>;

#[derive(Debug)]
pub enum RuntimeError {
    Bind { port: u16, detail: String },
    PortOccupied { port: u16, detail: String },
    Initialize(String),
    TokenGeneration(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bind { port, detail } => {
                write!(formatter, "cannot bind 127.0.0.1:{port}: {detail}")
            }
            Self::PortOccupied { port, detail } => write!(
                formatter,
                "端口 {port} 已被占用，且 /api/health 未确认它是 Agent Hub（{detail}）。请关闭占用端口的程序，或用 --port 指定另一个端口。"
            ),
            Self::Initialize(detail) => {
                write!(formatter, "cannot initialize the desktop service: {detail}")
            }
            Self::TokenGeneration(detail) => {
                write!(
                    formatter,
                    "cannot generate the desktop write token: {detail}"
                )
            }
        }
    }
}

impl std::error::Error for RuntimeError {}

/// A running service plus the background tasks that keep desktop state in sync.
pub struct RunningService {
    pub mode: ServiceMode,
    pub base_url: String,
    pub initial_snapshot: RuntimeSnapshot,
    pub desktop_write_token: Option<String>,
    _state: Option<AppState>,
    shutdown: Option<oneshot::Sender<()>>,
    cancel: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningService {
    /// Stop the state monitor and gracefully stop the embedded HTTP server,
    /// joining both tasks with a bounded wait. The SQLite connection is dropped
    /// with the owned `AppState` when this method returns.
    pub async fn shutdown(mut self) {
        let _ = self.cancel.send(true);
        // Stop managed workers and wait for every process tree first: their
        // SSE connections close here, letting the HTTP server drain promptly.
        if let Some(state) = self._state.as_ref() {
            state.shutdown_runners().await;
        }
        if let Some(sender) = self.shutdown.take() {
            let _ = sender.send(());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for mut task in std::mem::take(&mut self.tasks) {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                task.abort();
                let _ = task.await;
                continue;
            }
            if tokio::time::timeout(remaining, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
        self._state = None;
    }
}

pub fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(750))
        .timeout(Duration::from_secs(2))
        .build()
        .expect("local HTTP client configuration is valid")
}

pub async fn start(
    config: DesktopConfig,
    on_snapshot: SnapshotCallback,
) -> Result<RunningService, RuntimeError> {
    let client = http_client();
    let listener = match TcpListener::bind(("127.0.0.1", config.port)).await {
        Ok(listener) => Some(listener),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
        Err(error) => {
            return Err(RuntimeError::Bind {
                port: config.port,
                detail: error.to_string(),
            });
        }
    };

    if let Some(listener) = listener {
        return start_embedded(config, listener, on_snapshot).await;
    }

    match probe_existing_hub(&client, config.port).await {
        Ok(()) => start_attached(config.port, client, on_snapshot).await,
        Err(detail) => Err(RuntimeError::PortOccupied {
            port: config.port,
            detail,
        }),
    }
}

async fn start_embedded(
    config: DesktopConfig,
    listener: TcpListener,
    on_snapshot: SnapshotCallback,
) -> Result<RunningService, RuntimeError> {
    let address = listener.local_addr().map_err(|error| {
        RuntimeError::Initialize(format!("cannot read listening address: {error}"))
    })?;
    let hub_url = format!("http://127.0.0.1:{}", address.port());
    let token =
        generate_write_token().map_err(|error| RuntimeError::TokenGeneration(error.to_string()))?;
    let harness_env = if config.smoke {
        Some(HarnessEnv::for_smoke(
            &config.data_dir,
            &config.db_path,
            hub_url.clone(),
        ))
    } else {
        None
    };
    let git: SharedGitEngine = Arc::new(LocalGitEngine::new(config.worktree_root.clone()));
    let state = AppState::open(
        &config.db_path,
        git,
        ServerOptions {
            hub_url: hub_url.clone(),
            desktop_write_token: Some(token.clone()),
            harness_env,
            ..ServerOptions::default()
        },
    )
    .map_err(|error| {
        RuntimeError::Initialize(format!(
            "cannot open database {}: {error}",
            config.db_path.display()
        ))
    })?;
    // `--smoke` must never launch external workers; every other embedded
    // desktop run enables the managed CLI runner supervisor.
    if !config.smoke {
        state.start_runners();
    }
    let initial_snapshot = snapshot_from_state(&state)
        .await
        .map_err(RuntimeError::Initialize)?;
    let app = router(state.clone());
    let (shutdown_sender, shutdown_receiver) = oneshot::channel::<()>();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_receiver.await;
            })
            .await;
    });
    let (cancel_sender, cancel_receiver) = watch::channel(false);
    let monitor_task = tokio::spawn(monitor_embedded(
        state.clone(),
        cancel_receiver,
        on_snapshot,
    ));
    Ok(RunningService {
        mode: ServiceMode::Embedded,
        base_url: hub_url,
        initial_snapshot,
        desktop_write_token: Some(token),
        _state: Some(state),
        shutdown: Some(shutdown_sender),
        cancel: cancel_sender,
        tasks: vec![server_task, monitor_task],
    })
}

fn generate_write_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        token.push(HEX[usize::from(byte >> 4)] as char);
        token.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    Ok(token)
}

async fn start_attached(
    port: u16,
    client: Client,
    on_snapshot: SnapshotCallback,
) -> Result<RunningService, RuntimeError> {
    let base_url = format!("http://127.0.0.1:{port}");
    let (initial_snapshot, _) = fetch_snapshot(&client, &base_url)
        .await
        .map_err(RuntimeError::Initialize)?;
    let (cancel_sender, cancel_receiver) = watch::channel(false);
    let monitor_task = tokio::spawn(monitor_attached(
        base_url.clone(),
        client,
        cancel_receiver,
        on_snapshot,
    ));
    Ok(RunningService {
        mode: ServiceMode::Attached,
        base_url,
        initial_snapshot,
        desktop_write_token: None,
        _state: None,
        shutdown: None,
        cancel: cancel_sender,
        tasks: vec![monitor_task],
    })
}

async fn snapshot_from_state(state: &AppState) -> Result<RuntimeSnapshot, String> {
    state
        .with_hub(|hub| {
            let status = hub.status_summary()?;
            Ok(RuntimeSnapshot {
                globally_paused: status.globally_paused,
                open_human_decisions: status.decisions.open_human,
                open_architect_decisions: status.decisions.open_architect,
            })
        })
        .await
        .map_err(|error| format!("cannot read Hub status: {error:?}"))
}

async fn monitor_embedded(
    state: AppState,
    mut cancel: watch::Receiver<bool>,
    callback: SnapshotCallback,
) {
    let (desktop_guard, mut events) = state.subscribe_as(AppState::DESKTOP_SSE_CLIENT);
    // Keep the desktop SSE slot reserved for the whole lifetime of the monitor.
    let _desktop_guard = desktop_guard;
    if let Ok(snapshot) = snapshot_from_state(&state).await {
        callback(snapshot);
    }
    let mut refresh_deadline: Option<tokio::time::Instant> = None;
    loop {
        if *cancel.borrow() {
            break;
        }
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
            }
            event = events.recv() => {
                match event {
                    Ok(published) => {
                        if is_critical_snapshot_event(published.event.event_type.as_str())
                            && refresh_deadline.is_none()
                        {
                            refresh_deadline =
                                Some(tokio::time::Instant::now() + SNAPSHOT_COALESCE_DELAY);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // The receiver missed events and cannot tell which types
                        // they were, so a refresh is mandatory (still coalesced).
                        if refresh_deadline.is_none() {
                            refresh_deadline =
                                Some(tokio::time::Instant::now() + SNAPSHOT_COALESCE_DELAY);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tokio::time::sleep_until(
                refresh_deadline.unwrap_or_else(tokio::time::Instant::now)
            ), if refresh_deadline.is_some() => {
                refresh_deadline = None;
                if let Ok(snapshot) = snapshot_from_state(&state).await {
                    callback(snapshot);
                }
            }
        }
    }
}

async fn monitor_attached(
    base_url: String,
    client: Client,
    mut cancel: watch::Receiver<bool>,
    callback: SnapshotCallback,
) {
    let mut backoff = Duration::from_millis(500);
    'monitor: loop {
        if *cancel.borrow() {
            break;
        }
        let (snapshot, latest_event_id) = match fetch_snapshot(&client, &base_url).await {
            Ok(result) => result,
            Err(_) => {
                if wait_or_cancel(&mut cancel, backoff).await {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        callback(snapshot);

        let mut events_url = format!("{base_url}/api/events?client=desktop");
        if let Some(cursor) = latest_event_id {
            events_url.push_str(&format!("&after_id={cursor}"));
        }
        let request = client
            .get(&events_url)
            .header("Accept", "text/event-stream")
            .send();
        let response = tokio::select! {
            _ = cancel.changed() => break 'monitor,
            response = request => response,
        };
        if let Ok(response) = response
            && response.status().is_success()
        {
            backoff = Duration::from_millis(500);
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            let mut refresh_deadline: Option<tokio::time::Instant> = None;
            loop {
                tokio::select! {
                    _ = cancel.changed() => break 'monitor,
                    next = stream.next() => {
                        match next {
                            Some(Ok(chunk)) => {
                                buffer.push_str(&String::from_utf8_lossy(&chunk));
                                while let Some(offset) = buffer.find('\n') {
                                    let mut line = buffer[..offset].to_owned();
                                    buffer.drain(..=offset);
                                    if line.ends_with('\r') {
                                        line.pop();
                                    }
                                    if let Some(data) = line.strip_prefix("data:") {
                                        let data = data.strip_prefix(' ').unwrap_or(data);
                                        if is_critical_sse_event(data)
                                            && refresh_deadline.is_none()
                                        {
                                            refresh_deadline = Some(
                                                tokio::time::Instant::now()
                                                    + SNAPSHOT_COALESCE_DELAY
                                            );
                                        }
                                    }
                                }
                            }
                            Some(Err(_)) | None => break,
                        }
                    }
                    _ = tokio::time::sleep_until(
                        refresh_deadline.unwrap_or_else(tokio::time::Instant::now)
                    ), if refresh_deadline.is_some() => {
                        refresh_deadline = None;
                        if let Ok((snapshot, _)) = fetch_snapshot(&client, &base_url).await {
                            callback(snapshot);
                        }
                    }
                }
            }
            if refresh_deadline.is_some()
                && let Ok((snapshot, _)) = fetch_snapshot(&client, &base_url).await
            {
                callback(snapshot);
            }
        }
        if wait_or_cancel(&mut cancel, backoff).await {
            break;
        }
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

async fn wait_or_cancel(cancel: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    if *cancel.borrow() {
        return true;
    }
    tokio::select! {
        changed = cancel.changed() => changed.is_err() || *cancel.borrow(),
        _ = tokio::time::sleep(duration) => false,
    }
}

async fn probe_existing_hub(client: &Client, port: u16) -> Result<(), String> {
    let health_url = format!("http://127.0.0.1:{port}/api/health");
    let response = client
        .get(&health_url)
        .send()
        .await
        .map_err(|error| format!("GET /api/health failed: {error}"))?;
    let status = response.status();
    if status.as_u16() != 200 {
        return Err(format!("GET /api/health returned HTTP {}", status.as_u16()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|error| format!("GET /api/health did not return JSON: {error}"))?;
    if value.get("name").and_then(Value::as_str) == Some("agent-hub") {
        Ok(())
    } else {
        Err("GET /api/health returned a different service name".to_owned())
    }
}

async fn fetch_snapshot(
    client: &Client,
    base_url: &str,
) -> Result<(RuntimeSnapshot, Option<i64>), String> {
    let response = client
        .get(format!("{base_url}/api/status"))
        .send()
        .await
        .map_err(|error| format!("GET /api/status failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GET /api/status returned HTTP {}", status.as_u16()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|error| format!("GET /api/status did not return JSON: {error}"))?;
    Ok((
        parse_status_snapshot(&value),
        value.get("latest_event_id").and_then(Value::as_i64),
    ))
}

fn count_u32(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .map(|count| count.min(u64::from(u32::MAX)) as u32)
}

/// Parse `/api/status` into the desktop snapshot. Older servers only expose
/// `decisions.open`; fall back to treating those as owner-facing decisions so
/// the tray red dot keeps alerting instead of silently disappearing.
fn parse_status_snapshot(value: &Value) -> RuntimeSnapshot {
    let decisions = value.get("decisions");
    let open = decisions.and_then(|item| item.get("open")).and_then(count_u32);
    let open_human = decisions
        .and_then(|item| item.get("open_human"))
        .and_then(count_u32);
    let open_architect = decisions
        .and_then(|item| item.get("open_architect"))
        .and_then(count_u32);
    let (open_human_decisions, open_architect_decisions) = match (open_human, open_architect) {
        (Some(human), Some(architect)) => (human, architect),
        (Some(human), None) => (human, 0),
        (None, architect) => (open.unwrap_or(0), architect.unwrap_or(0)),
    };
    RuntimeSnapshot {
        globally_paused: value
            .get("globally_paused")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        open_human_decisions,
        open_architect_decisions,
    }
}

pub async fn fetch_status_code(client: &Client, base_url: &str) -> Result<u16, String> {
    client
        .get(format!("{base_url}/api/status"))
        .send()
        .await
        .map(|response| response.status().as_u16())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::{
        Json, Router,
        extract::State,
        response::sse::{Event as SseEvent, KeepAlive, Sse},
        routing::get,
    };
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio::sync::{mpsc, watch};
    use tokio::time::{sleep, timeout};

    use super::{
        RuntimeError, RuntimeSnapshot, ServiceMode, SnapshotCallback, fetch_status_code,
        http_client, is_critical_snapshot_event, is_critical_sse_event, monitor_attached,
        parse_status_snapshot, start,
    };
    use crate::desktop::config::DesktopConfig;

    struct MonitorFixture {
        status_calls: AtomicUsize,
        event_sender: Mutex<Option<mpsc::UnboundedSender<Result<SseEvent, Infallible>>>>,
        connected: tokio::sync::Notify,
        event_query: Mutex<Option<String>>,
    }

    impl MonitorFixture {
        fn new() -> Self {
            Self {
                status_calls: AtomicUsize::new(0),
                event_sender: Mutex::new(None),
                connected: tokio::sync::Notify::new(),
                event_query: Mutex::new(None),
            }
        }
    }

    async fn monitor_status(State(fixture): State<Arc<MonitorFixture>>) -> Json<Value> {
        let call = fixture.status_calls.fetch_add(1, Ordering::SeqCst) + 1;
        Json(json!({
            "globally_paused": false,
            "decisions": { "open": call - 1 },
            "latest_event_id": 0,
        }))
    }

    async fn monitor_events(
        State(fixture): State<Arc<MonitorFixture>>,
        axum::extract::RawQuery(query): axum::extract::RawQuery,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        *fixture.event_query.lock().unwrap() = query;
        let (sender, receiver) = mpsc::unbounded_channel();
        *fixture.event_sender.lock().unwrap() = Some(sender);
        fixture.connected.notify_one();
        let stream = async_stream::stream! {
            let mut receiver = receiver;
            while let Some(event) = receiver.recv().await {
                yield event;
            }
        };
        Sse::new(stream).keep_alive(KeepAlive::default())
    }

    #[test]
    fn snapshot_monitor_only_treats_state_affecting_events_as_critical() {
        for event_type in [
            "decision_created",
            "decision_resolved",
            "decision_escalated_to_human",
            "initiative_paused",
            "initiative_resumed",
        ] {
            assert!(is_critical_snapshot_event(event_type));
            assert!(is_critical_sse_event(
                &json!({ "event_type": event_type }).to_string()
            ));
        }
        for event_type in [
            "submission_received",
            "work_package_state_changed",
            "work_package_claimed",
            "gate_passed",
            "review_approved",
            "session_registered",
        ] {
            assert!(!is_critical_snapshot_event(event_type));
            assert!(!is_critical_sse_event(
                &json!({ "event_type": event_type }).to_string()
            ));
        }
        assert!(!is_critical_sse_event("not json"));
        assert!(!is_critical_sse_event(r#"{"event_type":"unknown"}"#));
    }

    #[test]
    fn status_snapshot_splits_decision_tiers_and_falls_back_for_legacy_servers() {
        let split = parse_status_snapshot(&json!({
            "globally_paused": true,
            "decisions": { "open": 5, "resolved": 2, "open_human": 2, "open_architect": 3 },
        }));
        assert_eq!(
            split,
            RuntimeSnapshot {
                globally_paused: true,
                open_human_decisions: 2,
                open_architect_decisions: 3,
            }
        );

        // Old servers only report decisions.open: never drop those from the
        // owner-facing count, otherwise the tray alert would silently vanish.
        let legacy = parse_status_snapshot(&json!({
            "globally_paused": false,
            "decisions": { "open": 4, "resolved": 1 },
        }));
        assert_eq!(
            legacy,
            RuntimeSnapshot {
                globally_paused: false,
                open_human_decisions: 4,
                open_architect_decisions: 0,
            }
        );

        let empty = parse_status_snapshot(&json!({}));
        assert_eq!(empty, RuntimeSnapshot::default());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attached_monitor_filters_and_coalesces_snapshot_refreshes() {
        let fixture = Arc::new(MonitorFixture::new());
        let app = Router::new()
            .route("/api/status", get(monitor_status))
            .route("/api/events", get(monitor_events))
            .with_state(fixture.clone());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let snapshots = Arc::new(Mutex::new(Vec::<RuntimeSnapshot>::new()));
        let sink = snapshots.clone();
        let callback: SnapshotCallback =
            Arc::new(move |snapshot| sink.lock().unwrap().push(snapshot));
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let monitor = tokio::spawn(monitor_attached(
            format!("http://127.0.0.1:{}", address.port()),
            http_client(),
            cancel_rx,
            callback,
        ));
        let sender = timeout(Duration::from_secs(3), async {
            loop {
                fixture.connected.notified().await;
                if let Some(sender) = fixture.event_sender.lock().unwrap().clone() {
                    break sender;
                }
            }
        })
        .await
        .expect("monitor must connect to the mocked SSE stream");
        assert_eq!(fixture.status_calls.load(Ordering::SeqCst), 1);
        let event_query = fixture
            .event_query
            .lock()
            .unwrap()
            .clone()
            .expect("mock SSE handler must record its query string");
        assert!(
            event_query.split('&').any(|pair| pair == "client=desktop"),
            "desktop monitor must report client=desktop: {event_query}"
        );

        let send = |event_type: &str| {
            let data = json!({ "id": 1, "event_type": event_type });
            sender
                .send(Ok(SseEvent::default().json_data(data).unwrap()))
                .unwrap();
        };

        for event_type in [
            "submission_received",
            "work_package_state_changed",
            "gate_passed",
            "review_approved",
            "session_registered",
        ] {
            send(event_type);
        }
        sleep(Duration::from_millis(350)).await;
        assert_eq!(
            fixture.status_calls.load(Ordering::SeqCst),
            1,
            "non-critical events must not fetch /api/status"
        );
        assert_eq!(snapshots.lock().unwrap().len(), 1);

        for index in 0..10 {
            send(if index % 2 == 0 {
                "decision_created"
            } else {
                "initiative_paused"
            });
        }
        sleep(Duration::from_millis(80)).await;
        assert_eq!(
            fixture.status_calls.load(Ordering::SeqCst),
            1,
            "a critical burst must be coalesced instead of fetching per event"
        );
        timeout(Duration::from_secs(2), async {
            while fixture.status_calls.load(Ordering::SeqCst) < 2 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the coalesced refresh must run after its window");
        assert_eq!(fixture.status_calls.load(Ordering::SeqCst), 2);
        sleep(Duration::from_millis(150)).await;
        assert_eq!(
            fixture.status_calls.load(Ordering::SeqCst),
            2,
            "the whole critical burst must share one refresh"
        );
        assert_eq!(
            snapshots
                .lock()
                .unwrap()
                .last()
                .copied()
                .unwrap()
                .open_human_decisions,
            1
        );

        send("decision_resolved");
        sleep(Duration::from_millis(80)).await;
        assert_eq!(fixture.status_calls.load(Ordering::SeqCst), 2);
        timeout(Duration::from_secs(2), async {
            while fixture.status_calls.load(Ordering::SeqCst) < 3 {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a later critical event schedules the next coalesced refresh");
        assert_eq!(fixture.status_calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            snapshots
                .lock()
                .unwrap()
                .last()
                .copied()
                .unwrap()
                .open_human_decisions,
            2
        );

        let _ = cancel_tx.send(true);
        let joined = timeout(Duration::from_secs(2), monitor)
            .await
            .expect("attached monitor must stop promptly");
        joined.expect("attached monitor task must join cleanly");
        server.abort();
    }

    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    }

    fn config(port: u16, root: &std::path::Path, name: &str) -> DesktopConfig {
        let db = root.join(format!("{name}.db"));
        let worktrees = root.join(format!("{name}-worktrees"));
        let config = DesktopConfig::parse_args_in_dir(
            [
                "--port".to_owned(),
                port.to_string(),
                "--db".to_owned(),
                db.to_string_lossy().into_owned(),
                "--worktree-root".to_owned(),
                worktrees.to_string_lossy().into_owned(),
            ],
            root,
        )
        .unwrap();
        config.ensure_directories().unwrap();
        config
    }

    fn recording_callback() -> (Arc<Mutex<Option<RuntimeSnapshot>>>, SnapshotCallback) {
        let seen = Arc::new(Mutex::new(None));
        let sink = seen.clone();
        let callback: SnapshotCallback =
            Arc::new(move |snapshot| *sink.lock().unwrap() = Some(snapshot));
        (seen, callback)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn embedded_service_serves_and_a_second_port_user_attaches_without_opening_its_database()
    {
        let temp = tempfile::tempdir().unwrap();
        let port = free_port();
        let (seen, callback) = recording_callback();
        let embedded = start(config(port, temp.path(), "primary"), callback)
            .await
            .expect("start embedded service");
        assert_eq!(embedded.mode, ServiceMode::Embedded);
        assert_eq!(embedded.base_url, format!("http://127.0.0.1:{port}"));
        assert_eq!(
            embedded.initial_snapshot,
            RuntimeSnapshot {
                globally_paused: false,
                open_human_decisions: 0,
                open_architect_decisions: 0,
            }
        );
        assert_eq!(
            fetch_status_code(&http_client(), &embedded.base_url)
                .await
                .unwrap(),
            200
        );
        assert_eq!(*seen.lock().unwrap(), Some(embedded.initial_snapshot));

        let attached_config = config(port, temp.path(), "attached");
        let (second_seen, second_callback) = recording_callback();
        let attached = start(attached_config.clone(), second_callback)
            .await
            .expect("attach to the existing Agent Hub");
        assert_eq!(attached.mode, ServiceMode::Attached);
        assert_eq!(attached.base_url, format!("http://127.0.0.1:{port}"));
        assert_eq!(attached.initial_snapshot, embedded.initial_snapshot);
        assert!(
            !attached_config.db_path.exists(),
            "attached mode must not open or create its own database"
        );
        let _ = second_seen;

        attached.shutdown().await;
        assert_eq!(
            fetch_status_code(&http_client(), &embedded.base_url)
                .await
                .unwrap(),
            200,
            "closing the attached client must not stop the existing service"
        );
        embedded.shutdown().await;
        TcpListener::bind(("127.0.0.1", port))
            .await
            .expect("embedded shutdown releases its port");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn embedded_monitor_subscribes_as_desktop_client() {
        let temp = tempfile::tempdir().unwrap();
        let port = free_port();
        let (_, callback) = recording_callback();
        let embedded = start(config(port, temp.path(), "desktop-kind"), callback)
            .await
            .expect("start embedded service");
        let client = http_client();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let response = client
                .get(format!("{}/api/status", embedded.base_url))
                .send()
                .await
                .expect("GET /api/status");
            assert_eq!(response.status().as_u16(), 200);
            let status: Value = response.json().await.expect("status JSON");
            let by_client = status["sse_subscribers_by_client"]
                .as_object()
                .expect("sse_subscribers_by_client object");
            let sum: u64 = by_client
                .values()
                .map(|count| count.as_u64().expect("subscriber count"))
                .sum();
            let desktop = by_client["desktop"].as_u64().unwrap_or(0);
            let total = status["sse_subscribers"].as_u64().unwrap_or(0);
            if desktop == 1 && total == 1 && total == sum {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "embedded monitor must register as a desktop SSE client: {status}"
            );
            sleep(Duration::from_millis(20)).await;
        }
        embedded.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn occupied_non_agent_hub_port_returns_a_clear_error_without_creating_a_database() {
        let temp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/api/health",
            get(|| async { Json(json!({"name": "other-local-service"})) }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let config = config(port, temp.path(), "blocked");
        let (_, callback) = recording_callback();
        let error = match start(config.clone(), callback).await {
            Ok(_) => panic!("a foreign service on the port must not be attached"),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            RuntimeError::PortOccupied { port: reported, .. } if *reported == port
        ));
        assert!(error.to_string().contains("端口"));
        assert!(
            !config.db_path.exists(),
            "a failed bind/probe must not create or migrate a database"
        );
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn smoke_mode_disables_the_managed_runner_supervisor() {
        let temp = tempfile::tempdir().unwrap();
        let port = free_port();
        let (_, callback) = recording_callback();
        let db = temp.path().join("smoke.db");
        let worktrees = temp.path().join("smoke-worktrees");
        let config = DesktopConfig::parse_args_in_dir(
            [
                "--port".to_owned(),
                port.to_string(),
                "--db".to_owned(),
                db.to_string_lossy().into_owned(),
                "--worktree-root".to_owned(),
                worktrees.to_string_lossy().into_owned(),
                "--smoke".to_owned(),
            ],
            temp.path(),
        )
        .unwrap();
        assert!(config.smoke);
        config.ensure_directories().unwrap();
        let service = start(config, callback)
            .await
            .expect("start embedded smoke service");
        let token = service
            .desktop_write_token
            .clone()
            .expect("embedded service exposes its desktop write token");
        let client = http_client();

        let response = client
            .get(format!("{}/api/runners/status", service.base_url))
            .send()
            .await
            .expect("GET /api/runners/status");
        assert_eq!(response.status().as_u16(), 200);
        let status: Value = response.json().await.expect("runners status JSON");
        assert_eq!(status["enabled"], json!(false), "{status}");
        let runners = status["runners"].as_array().expect("runners array");
        assert_eq!(runners.len(), 3);
        for runner in runners {
            assert_eq!(runner["status"], json!("stopped"), "{runner}");
            assert!(runner["pid"].is_null(), "{runner}");
            assert_eq!(runner["restart_count"], json!(0), "{runner}");
        }

        // Manual writes are rejected while `--smoke` keeps the supervisor off.
        for action in ["restart", "toggle"] {
            let response = client
                .post(format!("{}/api/runners/pi_agent/{action}", service.base_url))
                .header("Origin", &service.base_url)
                .header("X-Agent-Hub-Desktop-Token", &token)
                .send()
                .await
                .expect("POST runner action");
            assert_eq!(response.status().as_u16(), 409, "{action}");
            let body: Value = response.json().await.expect("runner action error JSON");
            assert_eq!(body["error"]["code"], json!("runners_disabled"));
        }

        let response = client
            .get(format!("{}/api/runners/pi_agent/logs", service.base_url))
            .send()
            .await
            .expect("GET /api/runners/pi_agent/logs");
        assert_eq!(response.status().as_u16(), 200);
        let logs: Value = response.json().await.expect("runner logs JSON");
        assert_eq!(logs["count"], json!(0));
        assert!(logs["logs"].as_array().expect("logs array").is_empty());

        service.shutdown().await;
    }
}
