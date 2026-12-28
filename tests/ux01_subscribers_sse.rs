mod support;

use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};
use support::*;
use tokio::time::{Instant, sleep, timeout};

const CLIENT_KINDS: [&str; 6] = [
    "dsh_bridge",
    "dashboard",
    "panel",
    "wait",
    "desktop",
    "other",
];

#[derive(Debug, Clone)]
struct RawBlock {
    event: Option<String>,
    id: Option<String>,
    data: Option<String>,
}

struct RawSse {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl RawSse {
    async fn open(http: &TestHttp, path: &str) -> Self {
        let response = timeout(
            Duration::from_secs(3),
            http.client.get(http.url(path)).send(),
        )
        .await
        .unwrap_or_else(|_| panic!("timed out opening SSE {path}"))
        .unwrap_or_else(|error| panic!("opening SSE {path} failed: {error}"));
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "SSE {path} must respond with 200"
        );
        Self {
            response,
            buffer: Vec::new(),
        }
    }

    fn take_block(&mut self) -> Option<RawBlock> {
        let position = self.buffer.windows(2).position(|w| w == b"\n\n")?;
        let block: Vec<u8> = self.buffer.drain(..position + 2).collect();
        let text = std::str::from_utf8(&block[..position]).expect("SSE block must be UTF-8");
        let mut event = None;
        let mut id = None;
        let mut data_lines = Vec::new();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.starts_with(':') {
                continue;
            }
            if let Some(value) = line.strip_prefix("event:") {
                event = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
            } else if let Some(value) = line.strip_prefix("id:") {
                id = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
            } else if let Some(value) = line.strip_prefix("data:") {
                data_lines.push(value.strip_prefix(' ').unwrap_or(value));
            }
        }
        let data = (!data_lines.is_empty()).then(|| data_lines.join("\n"));
        Some(RawBlock { event, id, data })
    }

    /// Return the next complete SSE block, including comment-only keep-alive
    /// blocks. Returns `None` when `wait` elapses or the stream closes.
    async fn next_block(&mut self, wait: Duration) -> Option<RawBlock> {
        if let Some(block) = self.take_block() {
            return Some(block);
        }
        let deadline = Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match timeout(remaining, self.response.chunk()).await {
                Err(_) => return None,
                Ok(Ok(Some(chunk))) => {
                    self.buffer.extend_from_slice(&chunk);
                    if let Some(block) = self.take_block() {
                        return Some(block);
                    }
                }
                Ok(Ok(None)) => return None,
                Ok(Err(error)) => panic!("reading SSE stream failed: {error}"),
            }
        }
    }

    /// Return the next block carrying a `data:` payload, skipping keep-alive
    /// blocks. Returns `None` when `wait` elapses or the stream closes.
    async fn next_data_block(&mut self, wait: Duration) -> Option<RawBlock> {
        let deadline = Instant::now() + wait;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.next_block(remaining).await {
                Some(block) if block.data.is_some() => return Some(block),
                Some(_) => continue,
                None => return None,
            }
        }
    }
}

async fn collect_blocks(stream: &mut RawSse, window: Duration) -> Vec<RawBlock> {
    let deadline = Instant::now() + window;
    let mut blocks = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match stream.next_block(remaining).await {
            Some(block) => blocks.push(block),
            None => return blocks,
        }
    }
}

async fn drain_backlog(stream: &mut RawSse) {
    while let Some(block) = stream.next_data_block(Duration::from_millis(150)).await {
        assert_snapshot_invariants(&block);
    }
}

async fn next_snapshot_frame(stream: &mut RawSse, label: &str) -> RawBlock {
    let frame = stream
        .next_data_block(Duration::from_secs(2))
        .await
        .unwrap_or_else(|| {
            panic!(
                "{label} timed out waiting for a subscribers_changed frame; buffered: {:?}",
                String::from_utf8_lossy(&stream.buffer)
            )
        });
    assert_snapshot_invariants(&frame);
    frame
}

async fn wait_status<F>(http: &TestHttp, mut predicate: F) -> Value
where
    F: FnMut(&Value) -> bool,
{
    let last = std::sync::Arc::new(std::sync::Mutex::new(Value::Null));
    let observed = std::sync::Arc::clone(&last);
    let attempt = timeout(Duration::from_secs(2), async move {
        loop {
            let (status, value) = http.get("/api/status").await;
            assert_eq!(status, StatusCode::OK, "GET /api/status failed: {value}");
            if predicate(&value) {
                return value;
            }
            *observed.lock().unwrap() = value;
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    attempt.unwrap_or_else(|_| {
        let last = last.lock().unwrap().clone();
        panic!("timed out waiting for /api/status condition; last response: {last}")
    })
}

fn sum_of(by_client: &Value) -> u64 {
    let object = by_client
        .as_object()
        .unwrap_or_else(|| panic!("sse_subscribers_by_client must be an object: {by_client}"));
    assert_eq!(
        object.len(),
        6,
        "sse_subscribers_by_client must carry all six kinds: {by_client}"
    );
    object
        .values()
        .map(|count| {
            count
                .as_u64()
                .unwrap_or_else(|| panic!("subscriber count must be an unsigned integer: {count}"))
        })
        .sum()
}

fn assert_snapshot_invariants(frame: &RawBlock) -> Value {
    assert_eq!(
        frame.event.as_deref(),
        Some("subscribers_changed"),
        "expected a subscribers_changed frame: {frame:?}"
    );
    assert_eq!(
        frame.id, None,
        "subscribers_changed must not set an SSE id: {frame:?}"
    );
    let data = frame
        .data
        .as_deref()
        .unwrap_or_else(|| panic!("subscribers_changed frame has no data: {frame:?}"));
    let value: Value = serde_json::from_str(data)
        .unwrap_or_else(|error| panic!("subscribers_changed data is not JSON ({error}): {data}"));
    let by_client = value
        .get("sse_subscribers_by_client")
        .unwrap_or_else(|| panic!("snapshot is missing sse_subscribers_by_client: {data}"));
    let total = value
        .get("sse_subscribers")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("snapshot is missing sse_subscribers: {data}"));
    let sum = sum_of(by_client);
    assert_eq!(
        total, sum,
        "sse_subscribers must equal the sum of the six kinds: {data}"
    );
    value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_and_panel_streams_receive_subscribers_changed_when_dsh_bridge_connects_and_disconnects()
 {
    let server = TestServer::start().await;
    let http = &server.http;

    let mut dashboard = RawSse::open(http, "/api/events?client=dashboard").await;
    let mut panel = RawSse::open(http, "/api/events?client=panel").await;
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["dashboard"] == 1
            && status["sse_subscribers_by_client"]["panel"] == 1
    })
    .await;
    drain_backlog(&mut dashboard).await;
    drain_backlog(&mut panel).await;

    let bridge = RawSse::open(http, "/api/events?client=dsh_bridge").await;
    for (label, stream) in [("dashboard", &mut dashboard), ("panel", &mut panel)] {
        let label = format!("{label} after dsh_bridge connect");
        let frame = next_snapshot_frame(stream, &label).await;
        let value = assert_snapshot_invariants(&frame);
        assert_eq!(
            value["sse_subscribers_by_client"]["dsh_bridge"],
            1,
            "{label} must report the dsh_bridge connect: {}",
            frame.data.as_deref().unwrap_or("")
        );
        assert_eq!(
            value["sse_subscribers"],
            3,
            "{label} must report total 3 after dsh_bridge connects: {}",
            frame.data.as_deref().unwrap_or("")
        );
    }

    drop(bridge);
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["dsh_bridge"] == 0
    })
    .await;
    for (label, stream) in [("dashboard", &mut dashboard), ("panel", &mut panel)] {
        let label = format!("{label} after dsh_bridge disconnect");
        let frame = next_snapshot_frame(stream, &label).await;
        let value = assert_snapshot_invariants(&frame);
        assert_eq!(
            value["sse_subscribers_by_client"]["dsh_bridge"],
            0,
            "{label} must report the dsh_bridge disconnect: {}",
            frame.data.as_deref().unwrap_or("")
        );
        assert_eq!(
            value["sse_subscribers"],
            2,
            "{label} must report total 2 after dsh_bridge disconnects: {}",
            frame.data.as_deref().unwrap_or("")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscribers_changed_does_not_touch_timeline_events_or_latest_event_id() {
    let repo = GitRepo::new();
    let server = TestServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();

    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "code": "REQ-UX01",
                "title": "UX01 subscriber snapshot isolation",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# UX01 blueprint\n",
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "create initiative failed: {initiative}"
    );

    let (status, before) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    let latest = before["latest_event_id"]
        .as_i64()
        .unwrap_or_else(|| panic!("initiative creation must emit a timeline event: {before}"));
    assert!(latest > 0, "latest_event_id must be positive: {before}");

    let mut sentinel =
        RawSse::open(http, &format!("/api/events?client=other&after_id={latest}")).await;
    let mut dashboard = RawSse::open(
        http,
        &format!("/api/events?client=dashboard&after_id={latest}"),
    )
    .await;
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["other"] == 1
            && status["sse_subscribers_by_client"]["dashboard"] == 1
    })
    .await;
    drain_backlog(&mut dashboard).await;

    let mut dashboard_frames: Vec<RawBlock> = Vec::new();
    for kind in ["dsh_bridge", "panel", "desktop"] {
        let stream = RawSse::open(http, &format!("/api/events?client={kind}")).await;
        wait_status(http, |status| {
            status["sse_subscribers_by_client"][kind] == 1
        })
        .await;
        let frame =
            next_snapshot_frame(&mut dashboard, &format!("dashboard after {kind} connect")).await;
        let value = assert_snapshot_invariants(&frame);
        assert_eq!(
            value["sse_subscribers_by_client"][kind],
            1,
            "dashboard must observe the {kind} connect: {}",
            frame.data.as_deref().unwrap_or("")
        );
        dashboard_frames.push(frame);
        drop(stream);
        wait_status(http, |status| {
            status["sse_subscribers_by_client"][kind] == 0
        })
        .await;
        let frame = next_snapshot_frame(
            &mut dashboard,
            &format!("dashboard after {kind} disconnect"),
        )
        .await;
        let value = assert_snapshot_invariants(&frame);
        assert_eq!(
            value["sse_subscribers_by_client"][kind],
            0,
            "dashboard must observe the {kind} disconnect: {}",
            frame.data.as_deref().unwrap_or("")
        );
        dashboard_frames.push(frame);
    }

    let sentinel_blocks = collect_blocks(&mut sentinel, Duration::from_millis(400)).await;
    let sentinel_data: Vec<&RawBlock> = sentinel_blocks
        .iter()
        .filter(|block| block.data.is_some())
        .collect();
    assert!(
        sentinel_data.is_empty(),
        "subscribers_changed must not emit timeline events: {sentinel_data:?}"
    );

    let (status, after) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after["latest_event_id"], before["latest_event_id"],
        "subscriber churn must not advance latest_event_id: {after}"
    );

    let dashboard_blocks = collect_blocks(&mut dashboard, Duration::from_millis(300)).await;
    dashboard_frames.extend(dashboard_blocks);
    let snapshots: Vec<&RawBlock> = dashboard_frames
        .iter()
        .filter(|block| block.event.as_deref() == Some("subscribers_changed"))
        .collect();
    assert!(
        !snapshots.is_empty(),
        "dashboard must receive at least one subscribers_changed frame: {dashboard_frames:?}"
    );
    for block in &dashboard_frames {
        assert_eq!(
            block.id, None,
            "dashboard stream must not receive timeline ids during subscriber churn: {block:?}"
        );
        if block.data.is_some() {
            assert_snapshot_invariants(block);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_wait_and_dsh_bridge_streams_never_receive_subscribers_changed() {
    let server = TestServer::start().await;
    let http = &server.http;

    let mut other = RawSse::open(http, "/api/events").await;
    let mut wait_stream = RawSse::open(http, "/api/events?client=wait").await;
    let mut bridge = RawSse::open(http, "/api/events?client=dsh_bridge").await;
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["other"] == 1
            && status["sse_subscribers_by_client"]["wait"] == 1
            && status["sse_subscribers_by_client"]["dsh_bridge"] == 1
    })
    .await;

    for (label, stream) in [
        ("other", &mut other),
        ("wait", &mut wait_stream),
        ("dsh_bridge", &mut bridge),
    ] {
        while let Some(block) = stream.next_data_block(Duration::from_millis(150)).await {
            assert_ne!(
                block.event.as_deref(),
                Some("subscribers_changed"),
                "{label} must not receive subscribers_changed while draining: {block:?}"
            );
        }
    }

    let dashboard = RawSse::open(http, "/api/events?client=dashboard").await;
    let second_bridge = RawSse::open(http, "/api/events?client=dsh_bridge").await;
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["dashboard"] == 1
            && status["sse_subscribers_by_client"]["dsh_bridge"] == 2
    })
    .await;
    drop(dashboard);
    drop(second_bridge);
    wait_status(http, |status| {
        status["sse_subscribers_by_client"]["dashboard"] == 0
            && status["sse_subscribers_by_client"]["dsh_bridge"] == 1
    })
    .await;

    for (label, stream) in [
        ("other", &mut other),
        ("wait", &mut wait_stream),
        ("dsh_bridge", &mut bridge),
    ] {
        let blocks = collect_blocks(stream, Duration::from_millis(400)).await;
        for block in &blocks {
            assert_ne!(
                block.event.as_deref(),
                Some("subscribers_changed"),
                "{label} must never receive subscribers_changed: {block:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_client_counts_as_desktop_and_total_equals_sum_of_six_kinds() {
    let server = TestServer::start().await;
    let http = &server.http;

    let _bridge = RawSse::open(http, "/api/events?client=dsh_bridge").await;
    let mut dashboard = RawSse::open(http, "/api/events?client=dashboard").await;
    let _panel = RawSse::open(http, "/api/events?client=panel").await;
    let _wait = RawSse::open(http, "/api/events?client=wait").await;
    let desktop = RawSse::open(http, "/api/events?client=desktop").await;
    let _other = RawSse::open(http, "/api/events").await;

    let status = wait_status(http, |status| {
        let by_client = &status["sse_subscribers_by_client"];
        CLIENT_KINDS.iter().all(|kind| by_client[*kind] == 1) && status["sse_subscribers"] == 6
    })
    .await;
    assert_eq!(
        status["sse_subscribers_by_client"]["desktop"], 1,
        "desktop must be counted as its own kind: {status}"
    );
    assert_eq!(status["sse_subscribers"], 6, "status: {status}");
    assert_eq!(
        sum_of(&status["sse_subscribers_by_client"]),
        6,
        "status: {status}"
    );

    drain_backlog(&mut dashboard).await;

    drop(desktop);
    let after = wait_status(http, |status| {
        status["sse_subscribers_by_client"]["desktop"] == 0
    })
    .await;
    assert_eq!(after["sse_subscribers"], 5, "status: {after}");
    assert_eq!(
        sum_of(&after["sse_subscribers_by_client"]),
        5,
        "status: {after}"
    );
}
