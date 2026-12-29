use std::collections::HashSet;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};

use super::{
    OutputFormat, WaitArgs,
    client::{ApiClient, ClientError},
    sse::{SseEvent, SseParser},
};
use crate::{InitiativeStatus, TimelineEventType, WorkPackageStatus};

const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
struct WaitTarget {
    states: HashSet<String>,
    events: HashSet<String>,
    /// Virtual target: match a work package that currently has an OPEN
    /// ARCHITECT-tier decision. There is no dedicated work package status for
    /// this (non-goal), so snapshots consult `/api/decisions`.
    architect_blocked: bool,
}

impl WaitTarget {
    fn parse(raw: &[String]) -> Result<Self, String> {
        let mut states = HashSet::new();
        let mut events = HashSet::new();
        let mut architect_blocked = false;
        for entry in raw {
            for token in entry.split(',') {
                let token = token.trim();
                if token.is_empty() {
                    return Err("--until contains an empty target".into());
                }
                let upper = token.to_ascii_uppercase();
                if upper == "BLOCKED_ON_ARCHITECT" {
                    architect_blocked = true;
                    continue;
                }
                if WorkPackageStatus::parse(&upper).is_ok()
                    || InitiativeStatus::parse(&upper).is_ok()
                {
                    states.insert(upper);
                    continue;
                }
                let lower = token.to_ascii_lowercase().replace('-', "_");
                let event_type = TimelineEventType::parse(&lower).map_err(|_| {
                    format!(
                        "invalid --until target {token:?}: expected a work package/initiative status or timeline event type"
                    )
                })?;
                events.insert(event_type.as_str().to_owned());
            }
        }
        if states.is_empty() && events.is_empty() && !architect_blocked {
            return Err("--until must contain at least one target".into());
        }
        Ok(Self {
            states,
            events,
            architect_blocked,
        })
    }

    fn matches_event(&self, event: &Value) -> bool {
        let event_type = event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        if self.events.contains(event_type) {
            return true;
        }
        if self.architect_blocked
            && event_type == "decision_created"
            && event
                .pointer("/payload/owner_tier")
                .and_then(Value::as_str)
                == Some("ARCHITECT")
        {
            return true;
        }
        event
            .pointer("/payload/to")
            .and_then(Value::as_str)
            .is_some_and(|to| self.states.contains(to))
    }
}

#[derive(Debug)]
enum SnapshotHit {
    WorkPackage(Value),
    Initiative(Value),
}

impl SnapshotHit {
    fn summary(&self, latest_event_id: Option<i64>) -> Value {
        match self {
            Self::WorkPackage(package) => json!({
                "matched": "snapshot",
                "initiative_id": package.get("initiative_id"),
                "work_package_id": package.get("id"),
                "work_package_code": package.get("code"),
                "status": package.get("status"),
                "title": package.get("title"),
                "latest_event_id": latest_event_id,
            }),
            Self::Initiative(initiative) => json!({
                "matched": "snapshot",
                "initiative_id": initiative.get("id"),
                "initiative_code": initiative.get("code"),
                "status": initiative.get("status"),
                "title": initiative.get("title"),
                "latest_event_id": latest_event_id,
            }),
        }
    }
}

fn maybe_package_hit(
    package: &Value,
    target: &WaitTarget,
    architect_blocked_ids: &HashSet<i64>,
) -> Option<SnapshotHit> {
    let status_hit = package
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|status| target.states.contains(status));
    let architect_hit = target.architect_blocked
        && package
            .get("id")
            .and_then(Value::as_i64)
            .is_some_and(|id| architect_blocked_ids.contains(&id));
    if status_hit || architect_hit {
        Some(SnapshotHit::WorkPackage(package.clone()))
    } else {
        None
    }
}

fn maybe_initiative_hit(initiative: &Value, target: &WaitTarget) -> Option<SnapshotHit> {
    initiative
        .get("status")
        .and_then(Value::as_str)
        .filter(|status| target.states.contains(*status))?;
    Some(SnapshotHit::Initiative(initiative.clone()))
}

async fn find_snapshot_hit(
    client: &ApiClient,
    args: &WaitArgs,
    target: &WaitTarget,
) -> Result<Option<SnapshotHit>, ClientError> {
    if target.states.is_empty() && !target.architect_blocked {
        return Ok(None);
    }
    let mut architect_blocked_ids: HashSet<i64> = HashSet::new();
    if target.architect_blocked {
        let decisions = client
            .get("/api/decisions?status=OPEN&owner_tier=ARCHITECT")
            .await?;
        if let Some(items) = decisions.as_array() {
            for decision in items {
                if let Some(work_package_id) = decision.get("work_package_id").and_then(Value::as_i64)
                {
                    architect_blocked_ids.insert(work_package_id);
                }
            }
        }
    }
    if let Some(work_package_id) = args.work_package {
        let package = client
            .get(&format!("/api/work-packages/{work_package_id}"))
            .await?;
        if args.initiative.is_some_and(|initiative_id| {
            package.get("initiative_id").and_then(Value::as_i64) != Some(initiative_id)
        }) {
            return Ok(None);
        }
        if let Some(hit) = maybe_package_hit(&package, target, &architect_blocked_ids) {
            return Ok(Some(hit));
        }
        if let Some(initiative_id) = package.get("initiative_id").and_then(Value::as_i64) {
            let initiative = client
                .get(&format!("/api/initiatives/{initiative_id}"))
                .await?;
            if let Some(hit) = maybe_initiative_hit(&initiative, target) {
                return Ok(Some(hit));
            }
        }
        return Ok(None);
    }
    if let Some(initiative_id) = args.initiative {
        let initiative = client
            .get(&format!("/api/initiatives/{initiative_id}"))
            .await?;
        if let Some(hit) = maybe_initiative_hit(&initiative, target) {
            return Ok(Some(hit));
        }
        let packages = client
            .get(&format!("/api/initiatives/{initiative_id}/work-packages"))
            .await?;
        if let Some(items) = packages.as_array() {
            for package in items {
                if let Some(hit) = maybe_package_hit(package, target, &architect_blocked_ids) {
                    return Ok(Some(hit));
                }
            }
        }
        return Ok(None);
    }
    let packages = client.get("/api/work-packages").await?;
    if let Some(items) = packages.as_array() {
        for package in items {
            if let Some(hit) = maybe_package_hit(package, target, &architect_blocked_ids) {
                return Ok(Some(hit));
            }
        }
    }
    let initiatives = client.get("/api/initiatives").await?;
    if let Some(items) = initiatives.as_array() {
        for initiative in items {
            if let Some(hit) = maybe_initiative_hit(initiative, target) {
                return Ok(Some(hit));
            }
        }
    }
    Ok(None)
}

fn event_summary(event: &Value) -> Value {
    json!({
        "matched": "event",
        "event_id": event.get("id"),
        "event_type": event.get("event_type"),
        "initiative_id": event.get("initiative_id"),
        "work_package_id": event.get("work_package_id"),
        "seat": event.get("actor"),
        "session_id": event.get("session_id"),
        "status": event.pointer("/payload/to").cloned().unwrap_or(Value::Null),
        "created_at": event.get("created_at"),
        "payload": event.get("payload"),
    })
}

fn format_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".into()),
    }
}

fn markdown_summary(summary: &Value) -> String {
    let mut lines = vec!["# Agent Hub wait 唤醒摘要".to_owned(), String::new()];
    let Some(object) = summary.as_object() else {
        return summary.to_string();
    };
    for (key, value) in object {
        if value.is_null() {
            continue;
        }
        let label = match key.as_str() {
            "matched" => "命中方式",
            "event_id" => "事件 ID",
            "event_type" => "事件类型",
            "initiative_id" => "需求单 ID",
            "initiative_code" => "需求单编码",
            "work_package_id" => "工作包 ID",
            "work_package_code" => "工作包编码",
            "status" => "状态",
            "seat" => "来源席位",
            "session_id" => "会话 ID",
            "title" => "标题",
            "latest_event_id" => "最新事件 ID",
            "created_at" => "发生时间（Unix ms）",
            "payload" => "载荷",
            other => other,
        };
        lines.push(format!("- **{label}**：{}", format_value(value)));
    }
    lines.join("\n")
}

fn print_summary(summary: &Value, format: OutputFormat) {
    match format {
        OutputFormat::Json => println!(
            "{}",
            serde_json::to_string(summary).unwrap_or_else(|_| "{}".to_owned())
        ),
        OutputFormat::Markdown => println!("{}", markdown_summary(summary)),
    }
}

fn globally_paused(status: &Value) -> bool {
    status
        .get("globally_paused")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn announce_timeout(timeout_secs: u64) -> u8 {
    eprintln!(
        "{}",
        json!({
            "status": "timeout",
            "exit_code": 124,
            "message": format!("wait timed out after {timeout_secs}s"),
        })
    );
    124
}

fn announce_paused() -> u8 {
    eprintln!(
        "{}",
        json!({
            "status": "paused",
            "exit_code": 125,
            "message": "global pause is active; wait aborted",
        })
    );
    125
}

fn events_path(args: &WaitArgs, cursor: i64) -> String {
    let mut path = format!("/api/events?after_id={cursor}&client=wait");
    if let Some(initiative) = args.initiative {
        path.push_str(&format!("&initiative={initiative}"));
    }
    if let Some(work_package) = args.work_package {
        path.push_str(&format!("&work_package={work_package}"));
    }
    path
}

fn event_id(event: &SseEvent) -> Option<i64> {
    event
        .id
        .or_else(|| event.data.get("id").and_then(Value::as_i64))
}

async fn retry_delay(deadline: Instant, delay: Duration) -> bool {
    tokio::select! {
        _ = sleep_until(deadline) => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::events_path;
    use crate::cli::{Cli, Command};

    #[test]
    fn wait_reports_the_wait_client_and_keeps_its_filters() {
        let cli = Cli::try_parse_from([
            "agent-hub",
            "wait",
            "--until",
            "DONE",
            "--initiative",
            "7",
            "--work-package",
            "9",
            "--after-id",
            "42",
        ])
        .expect("parse wait arguments");
        let Command::Wait(args) = cli.command else {
            panic!("wait command expected");
        };
        let path = events_path(&args, 42);
        assert!(
            path.contains("client=wait"),
            "wait must report its SSE client kind: {path}"
        );
        assert!(path.starts_with("/api/events?after_id=42"), "{path}");
        assert!(path.contains("initiative=7"), "{path}");
        assert!(path.contains("work_package=9"), "{path}");
    }

    #[test]
    fn wait_accepts_virtual_blocked_on_architect_target() {
        let cli = Cli::try_parse_from([
            "agent-hub",
            "wait",
            "--until",
            "BLOCKED_ON_ARCHITECT",
        ])
        .expect("parse virtual target");
        let Command::Wait(args) = cli.command else {
            panic!("wait command expected");
        };
        let target = super::WaitTarget::parse(&args.until).expect("parse wait target");
        assert!(target.architect_blocked);
        assert!(target.states.is_empty());

        let created_architect = serde_json::json!({
            "id": 1,
            "event_type": "decision_created",
            "work_package_id": 9,
            "payload": {"decision_id": 3, "owner_tier": "ARCHITECT"}
        });
        assert!(target.matches_event(&created_architect));
        let created_human = serde_json::json!({
            "id": 2,
            "event_type": "decision_created",
            "work_package_id": 9,
            "payload": {"decision_id": 4, "owner_tier": "HUMAN"}
        });
        assert!(!target.matches_event(&created_human));
        let escalated = serde_json::json!({
            "id": 3,
            "event_type": "decision_escalated_to_human",
            "work_package_id": 9,
            "payload": {"decision_id": 3, "owner_tier": "HUMAN"}
        });
        assert!(!target.matches_event(&escalated));
    }

    #[test]
    fn wait_keeps_blocked_on_human_and_combines_targets() {
        let cli = Cli::try_parse_from([
            "agent-hub",
            "wait",
            "--until",
            "BLOCKED_ON_HUMAN,BLOCKED_ON_ARCHITECT",
        ])
        .expect("parse combined targets");
        let Command::Wait(args) = cli.command else {
            panic!("wait command expected");
        };
        let target = super::WaitTarget::parse(&args.until).expect("parse wait target");
        assert!(target.states.contains("BLOCKED_ON_HUMAN"));
        assert!(target.architect_blocked);
        let state_event = serde_json::json!({
            "event_type": "work_package_state_changed",
            "payload": {"to": "BLOCKED_ON_HUMAN"}
        });
        assert!(target.matches_event(&state_event));
        let empty = super::WaitTarget::parse(&["blocked_on_architect, ".to_owned()])
            .expect_err("empty token must be rejected");
        assert!(empty.contains("empty"), "{empty}");
    }
}

pub async fn run(args: WaitArgs) -> Result<u8, String> {
    let target = WaitTarget::parse(&args.until)?;
    if args.after_id.is_some_and(|id| id < 0) {
        return Err("--after-id must be non-negative".into());
    }
    let client = ApiClient::new(&args.connection.url).map_err(|error| error.to_string())?;
    let status = client
        .get("/api/status")
        .await
        .map_err(|error| format!("cannot read status before waiting: {error}"))?;
    if globally_paused(&status) {
        return Ok(announce_paused());
    }
    let latest_event_id = status.get("latest_event_id").and_then(Value::as_i64);
    if let Some(hit) = find_snapshot_hit(&client, &args, &target)
        .await
        .map_err(|error| format!("cannot read wait snapshot: {error}"))?
    {
        // A pause may have landed while the snapshot was being read.
        let latest = client
            .get("/api/status")
            .await
            .map_err(|error| format!("cannot re-check pause state: {error}"))?;
        if globally_paused(&latest) {
            return Ok(announce_paused());
        }
        print_summary(&hit.summary(latest_event_id), args.format);
        return Ok(0);
    }
    if args.timeout_secs == 0 {
        return Ok(announce_timeout(0));
    }
    let mut cursor = args.after_id.unwrap_or(latest_event_id.unwrap_or(0));
    let deadline = Instant::now() + Duration::from_secs(args.timeout_secs);
    let mut status_tick = interval_at(Instant::now() + STATUS_POLL_INTERVAL, STATUS_POLL_INTERVAL);
    status_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut reconnect_delay = Duration::from_millis(100);

    loop {
        let path = events_path(&args, cursor);
        let response = tokio::select! {
            _ = sleep_until(deadline) => return Ok(announce_timeout(args.timeout_secs)),
            result = client.get_sse(&path) => result,
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if error.is_client_http_error() {
                    return Err(format!("event stream refused: {error}"));
                }
                let timed_out = retry_delay(deadline, reconnect_delay).await;
                if timed_out {
                    return Ok(announce_timeout(args.timeout_secs));
                }
                reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(1));
                continue;
            }
        };
        let mut chunks = response.bytes_stream();
        let mut parser = SseParser::new();
        loop {
            tokio::select! {
                _ = sleep_until(deadline) => {
                    return Ok(announce_timeout(args.timeout_secs));
                }
                _ = status_tick.tick() => {
                    if let Ok(Ok(status)) = timeout(Duration::from_millis(1_500), client.get("/api/status")).await
                        && globally_paused(&status)
                    {
                        return Ok(announce_paused());
                    }
                }
                chunk = chunks.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            let events = parser.push(&bytes).map_err(|error| error.to_string())?;
                            reconnect_delay = Duration::from_millis(100);
                            for event in events {
                                let Some(id) = event_id(&event) else {
                                    return Err("event stream delivered an event without an id".into());
                                };
                                if id <= cursor {
                                    continue;
                                }
                                cursor = id;
                                let event_type = event.data.get("event_type").and_then(Value::as_str).unwrap_or("");
                                if event_type == "initiative_paused" {
                                    return Ok(announce_paused());
                                }
                                if target.matches_event(&event.data) {
                                    print_summary(&event_summary(&event.data), args.format);
                                    return Ok(0);
                                }
                            }
                        }
                        Some(Err(error)) => {
                            let _ = error;
                            break;
                        }
                        None => break,
                    }
                }
            }
        }
        let timed_out = retry_delay(deadline, reconnect_delay).await;
        if timed_out {
            return Ok(announce_timeout(args.timeout_secs));
        }
        reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(1));
    }
}
