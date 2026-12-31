use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;

use async_stream::stream;
use axum::{
    extract::{RawQuery, State},
    http::HeaderMap,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use tokio::sync::broadcast::error::RecvError;
use url::form_urlencoded;

use super::{ApiError, AppState, PublishedEvent, input::normalize_token, state::SseClientKind};
use crate::{Actor, TimelineEvent, TimelineEventType};

/// One wake-up of the SSE event loop: either a broadcast timeline event or a
/// subscriber-count snapshot for dashboard/panel clients.
enum StreamWake {
    Broadcast(Result<Arc<PublishedEvent>, RecvError>),
    Snapshot(String),
    WatchClosed,
    DshCleanup(Result<Arc<str>, RecvError>),
    DshCleanupClosed,
}

const DEFAULT_REPLAY_LIMIT: usize = 50;

#[derive(Debug, Clone, Default)]
pub(crate) struct EventFilter {
    initiatives: Option<HashSet<i64>>,
    work_packages: Option<HashSet<i64>>,
    seats: Option<HashSet<String>>,
    event_types: Option<HashSet<String>>,
}

impl EventFilter {
    fn matches(&self, event: &TimelineEvent) -> bool {
        self.initiatives
            .as_ref()
            .is_none_or(|set| set.contains(&event.initiative_id))
            && self
                .work_packages
                .as_ref()
                .is_none_or(|set| event.work_package_id.is_some_and(|id| set.contains(&id)))
            && self
                .seats
                .as_ref()
                .is_none_or(|set| set.contains(event.actor.as_str()))
            && self
                .event_types
                .as_ref()
                .is_none_or(|set| set.contains(event.event_type.as_str()))
    }
}

fn parse_non_negative(raw: &str, name: &str) -> Result<i64, ApiError> {
    let value = raw
        .trim()
        .parse::<i64>()
        .map_err(|_| ApiError::bad_request(format!("{name} must be a non-negative integer")))?;
    if value < 0 {
        return Err(ApiError::bad_request(format!(
            "{name} must be a non-negative integer"
        )));
    }
    Ok(value)
}

fn csv_values<'a>(value: &'a str, name: &str) -> Result<Vec<&'a str>, ApiError> {
    let values: Vec<&str> = value.split(',').map(str::trim).collect();
    if values.is_empty() || values.iter().any(|item| item.is_empty()) {
        return Err(ApiError::bad_request(format!(
            "{name} filter must not contain an empty value"
        )));
    }
    Ok(values)
}

pub(crate) fn parse_event_query(
    raw: Option<&str>,
) -> Result<(EventFilter, Option<i64>, SseClientKind), ApiError> {
    let mut filter = EventFilter::default();
    let mut after_id: Option<i64> = None;
    let mut client = SseClientKind::Other;
    for (key, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        match key.as_ref() {
            "after_id" => {
                if after_id.is_some() {
                    return Err(ApiError::bad_request("after_id may be supplied only once"));
                }
                after_id = Some(parse_non_negative(&value, "after_id")?);
            }
            "initiative" | "initiatives" => {
                let set = filter.initiatives.get_or_insert_with(HashSet::new);
                for item in csv_values(&value, "initiative")? {
                    set.insert(parse_positive_id(item, "initiative")?);
                }
            }
            "work_package" | "work_packages" => {
                let set = filter.work_packages.get_or_insert_with(HashSet::new);
                for item in csv_values(&value, "work_package")? {
                    set.insert(parse_positive_id(item, "work_package")?);
                }
            }
            "seat" | "seats" | "actor" => {
                let set = filter.seats.get_or_insert_with(HashSet::new);
                for item in csv_values(&value, "seat")? {
                    let token = normalize_token(item);
                    let actor = Actor::parse(&token).map_err(|_| {
                        ApiError::bad_request(format!(
                            "unknown seat filter {item:?}; expected owner, architect, lead, or system"
                        ))
                    })?;
                    set.insert(actor.as_str().to_owned());
                }
            }
            "event_type" | "event_types" => {
                let set = filter.event_types.get_or_insert_with(HashSet::new);
                for item in csv_values(&value, "event_type")? {
                    let token = normalize_token(item);
                    let event_type = TimelineEventType::parse(&token).map_err(|_| {
                        ApiError::bad_request(format!("unknown event_type filter: {item:?}"))
                    })?;
                    set.insert(event_type.as_str().to_owned());
                }
            }
            "client" => {
                // Optional telemetry: unknown or repeated values never reject
                // the stream; normalization groups them under `other`.
                client = SseClientKind::normalize(Some(&value));
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown event query parameter: {other}"
                )));
            }
        }
    }
    Ok((filter, after_id, client))
}

fn parse_positive_id(raw: &str, name: &str) -> Result<i64, ApiError> {
    let value = raw
        .parse::<i64>()
        .map_err(|_| ApiError::bad_request(format!("{name} filter must be a positive integer")))?;
    if value <= 0 {
        return Err(ApiError::bad_request(format!(
            "{name} filter must be a positive integer"
        )));
    }
    Ok(value)
}

fn parse_last_event_id(headers: &HeaderMap) -> Result<Option<i64>, ApiError> {
    headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .map_err(|_| ApiError::bad_request("Last-Event-ID header is not valid UTF-8"))
                .and_then(|raw| parse_non_negative(raw, "Last-Event-ID"))
        })
        .transpose()
}

async fn load_after(state: &AppState, cursor: i64) -> Result<Vec<TimelineEvent>, ApiError> {
    state
        .with_hub(move |hub| hub.list_timeline_events_after(cursor))
        .await
}

/// Load the newest `limit` events with one indexed SQLite statement, then
/// restore ascending id order for SSE replay. Unlike `load_after(0)` this does
/// not read or serialize the entire historical timeline.
async fn load_latest(state: &AppState, limit: usize) -> Result<Vec<TimelineEvent>, ApiError> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    state
        .with_read(move |hub| {
            let mut statement = hub.conn.prepare_cached(
                "SELECT id, initiative_id, work_package_id, event_type, actor, session_id, payload, created_at
                 FROM timeline_events ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = statement.query_map([limit], |row| {
                let payload_raw: String = row.get(6)?;
                let payload = serde_json::from_str(&payload_raw).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        6,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;
                Ok(TimelineEvent {
                    id: row.get(0)?,
                    initiative_id: row.get(1)?,
                    work_package_id: row.get(2)?,
                    event_type: row.get(3)?,
                    actor: row.get(4)?,
                    session_id: row.get(5)?,
                    payload,
                    created_at: row.get(7)?,
                })
            })?;
            let mut events = Vec::new();
            for row in rows {
                events.push(row?);
            }
            events.reverse();
            Ok(events)
        })
        .await
}

pub(crate) async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Result<Response, ApiError> {
    let (filter, query_after, client_kind) = parse_event_query(raw_query.as_deref())?;
    let header_after = parse_last_event_id(&headers)?;
    // Both carriers are accepted. When both are present, take the larger
    // cursor so a reconnect can only move forward and never misses events.
    let after_id = match (header_after, query_after) {
        (Some(header), Some(query)) => Some(header.max(query)),
        (Some(header), None) => Some(header),
        (None, Some(query)) => Some(query),
        (None, None) => None,
    };
    let start_cursor = after_id.unwrap_or(0);

    // Subscribe before the SQLite snapshot. This closes the snapshot→stream
    // race and the cursor below deduplicates anything that appears in both.
    let (subscriber_guard, mut receiver) = state.subscribe_as(client_kind);
    // Only dashboard and panel streams mirror live subscriber counts. The
    // other client kinds stay on the original broadcast-only path.
    let mut subscriber_rx = matches!(client_kind, SseClientKind::Dashboard | SseClientKind::Panel)
        .then(|| state.subscribe_snapshot());
    let mut watch_active = subscriber_rx.is_some();
    let mut dsh_cleanup_rx = (client_kind == SseClientKind::DshBridge)
        .then(|| state.subscribe_dsh_cleanup());
    let mut dsh_cleanup_active = dsh_cleanup_rx.is_some();
    let history = match after_id {
        Some(cursor) => load_after(&state, cursor).await?,
        None => load_latest(&state, DEFAULT_REPLAY_LIMIT).await?,
    };
    let keep_alive_interval = state.options().keep_alive_interval;
    let stream_state = state.clone();

    let stream = stream! {
        // Own the RAII slot inside the generator: dropping the response body
        // (client disconnect, keep-alive failure or normal end) releases it.
        let _subscriber_guard = subscriber_guard;
        let mut pending: VecDeque<Arc<PublishedEvent>> =
            history.into_iter().filter_map(PublishedEvent::new).collect();
        let mut cursor = start_cursor;
        loop {
            while let Some(published) = pending.pop_front() {
                let event = &published.event;
                if event.id <= cursor {
                    continue;
                }
                cursor = event.id;
                if filter.matches(event) {
                    yield Ok::<Event, Infallible>(
                        Event::default()
                            .id(event.id.to_string())
                            .data(published.data.as_ref())
                    );
                }
            }
            let wake = if watch_active {
                let rx = subscriber_rx
                    .as_mut()
                    .expect("watch receiver exists while watch_active");
                tokio::select! {
                    changed = rx.changed() => match changed {
                        Ok(()) => {
                            // Drop the watch::Ref before yielding so the
                            // generator future stays Send.
                            let serialized = {
                                let latest = rx.borrow_and_update();
                                serde_json::to_string(&*latest)
                            };
                            StreamWake::Snapshot(
                                serialized.unwrap_or_else(|_| "{}".to_owned())
                            )
                        }
                        Err(_) => StreamWake::WatchClosed,
                    },
                    received = receiver.recv() => StreamWake::Broadcast(received),
                }
            } else if dsh_cleanup_active {
                let cleanup_rx = dsh_cleanup_rx
                    .as_mut()
                    .expect("dsh cleanup receiver exists while dsh_cleanup_active");
                tokio::select! {
                    cmd = cleanup_rx.recv() => match cmd {
                        Ok(json) => StreamWake::DshCleanup(Ok(json)),
                        Err(RecvError::Closed) => StreamWake::DshCleanupClosed,
                        Err(err) => StreamWake::DshCleanup(Err(err)),
                    },
                    received = receiver.recv() => StreamWake::Broadcast(received),
                }
            } else {
                StreamWake::Broadcast(receiver.recv().await)
            };
            match wake {
                StreamWake::Snapshot(json) => {
                    yield Ok::<Event, Infallible>(
                        Event::default().event("subscribers_changed").data(json)
                    );
                }
                StreamWake::WatchClosed => {
                    // The snapshot sender is gone; keep serving broadcast
                    // events without busy-polling the closed watch branch.
                    watch_active = false;
                }
                StreamWake::DshCleanup(Ok(json)) => {
                    yield Ok::<Event, Infallible>(
                        Event::default().event("dsh_sessions_cleanup").data(json.as_ref())
                    );
                }
                StreamWake::DshCleanup(Err(_)) => {}
                StreamWake::DshCleanupClosed => {
                    dsh_cleanup_active = false;
                }
                StreamWake::Broadcast(received) => match received {
                    Ok(published) => {
                        let event = &published.event;
                        if event.id <= cursor {
                            continue;
                        }
                        if event.id > cursor.saturating_add(1) {
                            match load_after(&stream_state, cursor).await {
                                Ok(events) if !events.is_empty() => pending.extend(
                                    events.into_iter().filter_map(PublishedEvent::new)
                                ),
                                Ok(_) => pending.push_back(published),
                                Err(_) => break,
                            }
                        } else {
                            pending.push_back(published);
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        match load_after(&stream_state, cursor).await {
                            Ok(events) => pending.extend(
                                events.into_iter().filter_map(PublishedEvent::new)
                            ),
                            Err(_) => break,
                        }
                    }
                    Err(RecvError::Closed) => break,
                },
            }
        }
    };

    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(keep_alive_interval)
            .text("keep-alive"),
    );
    Ok(sse.into_response())
}
