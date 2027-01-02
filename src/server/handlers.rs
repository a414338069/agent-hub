use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::HeaderMap,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use url::form_urlencoded;

use crate::hub::TimelineEventJson;
use crate::harness::{SeatPrefs, WorkflowProfile, load_prefs};

use super::{
    ApiError, AppState,
    input::{
        CreateInitiativeRequest, DshSessionsCleanupRequest, EscalateRequest, Escalation,
        HandoffRequest, PatchInitiativeRequest, ResolveDecisionRequest, ReviewRequest,
        SessionOperation, SessionRequest, SubmitRequest, UpdateBlueprintRequest, parse_body,
        parse_id, parse_seat, parse_work_packages,
    },
    operations,
    state::{DshSessionsCleanupCommand, DshSessionsCleanupReceipt, SseSubscribersByClient},
};
use crate::{
    CLIENT_KIND_HEADER, CleanupReport, Decision, DecisionStatus, GateEvidence, GateOutcome, Handoff,
    Hub, HubConfig, HubError, HumanEscalationInput, Initiative, InitiativeUsage, MCP_ARCHITECT_CLIENT,
    MergeCompletion, NewWorkPackage, OwnerTier, Seat, SessionRecord, SessionStatus, StatusSummary,
    SyncArchitectRequest, SyncArchitectResult, UsageLedgerEntry, UsageReport, WorkPackage,
    WorkPackageStatus,
};
use crate::config::RuntimeConfigPatch;

#[derive(Debug, Serialize)]
pub(crate) struct HealthResponse {
    name: &'static str,
    version: &'static str,
    status: &'static str,
}

#[derive(Debug, Serialize)]
pub(crate) struct StatusResponse {
    #[serde(flatten)]
    summary: StatusSummary,
    sse_subscribers: usize,
    sse_subscribers_by_client: SseSubscribersByClient,
    architect_review_count: u32,
    architect_rotate_hint: bool,
}

pub(crate) async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        name: "agent-hub",
        version: env!("CARGO_PKG_VERSION"),
        status: "ok",
    })
}

/// Resolve a requested workflow profile by exact id first, then by display
/// name, against the stored harness preferences.
fn resolve_workflow_profile(
    state: &AppState,
    requested: &str,
) -> Result<WorkflowProfile, ApiError> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request("profile_id must not be empty"));
    }
    let (env, _) = state.harness_env(None);
    let prefs = load_prefs(&env.prefs_path);
    let profiles = prefs.effective_profiles();
    if let Some(profile) = profiles
        .iter()
        .find(|profile| profile.id == trimmed)
        .or_else(|| profiles.iter().find(|profile| profile.name == trimmed))
    {
        return Ok(profile.clone());
    }
    let available: Vec<String> = profiles
        .iter()
        .map(|profile| format!("{} ({})", profile.id, profile.name))
        .collect();
    Err(ApiError::bad_request(format!(
        "unknown workflow profile {trimmed:?}; available profiles: {}",
        if available.is_empty() {
            "(none)".to_owned()
        } else {
            available.join(", ")
        }
    )))
}

pub(crate) async fn create_initiative(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<Initiative>, ApiError> {
    let request = CreateInitiativeRequest::parse(&body)?;
    let profile = match request.profile_id.as_deref() {
        Some(requested) => Some(resolve_workflow_profile(&state, requested)?),
        None => None,
    };
    let mut input = request.into_model();
    if let Some(profile) = profile {
        input.profile_id = Some(profile.id);
        input.profile_name = Some(profile.name);
        input.architect_harness = Some(profile.architect_harness);
        if input.delivery_harnesses.is_none() {
            input.delivery_harnesses = Some(profile.delivery_harnesses);
        }
    }
    let initiative = state
        .with_hub(move |hub| hub.create_initiative(input))
        .await?;
    Ok(Json(initiative))
}

pub(crate) async fn list_initiatives(
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<serde_json::Value>, ApiError> {
    let include_blueprint = form_urlencoded::parse(raw_query.as_deref().unwrap_or("").as_bytes())
        .any(|(key, value)| {
            key == "include"
                && value
                    .split(',')
                    .any(|item| item.trim().eq_ignore_ascii_case("blueprint"))
        });
    let mut initiatives = state.with_read(move |hub| hub.list_initiatives()).await?;
    let cache = state.main_merge_cache();
    let initiatives = tokio::task::spawn_blocking(move || {
        cache.probe_initiatives(&mut initiatives);
        initiatives
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking operation failed: {error}")))?;
    let mut payload = serde_json::to_value(&initiatives)
        .map_err(|error| ApiError::from(crate::HubError::Serialization(error.to_string())))?;
    if !include_blueprint {
        if let Some(items) = payload.as_array_mut() {
            for item in items {
                if let Some(object) = item.as_object_mut() {
                    object.remove("blueprint_markdown");
                }
            }
        }
    }
    Ok(Json(payload))
}

pub(crate) async fn get_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let mut initiative = state.with_read(move |hub| hub.get_initiative(id)).await?;
    let cache = state.main_merge_cache();
    let initiative = tokio::task::spawn_blocking(move || {
        cache.probe_initiative(&mut initiative);
        initiative
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking operation failed: {error}")))?;
    Ok(Json(initiative))
}

pub(crate) async fn patch_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = PatchInitiativeRequest::parse(&body)?;
    if request.max_concurrency.is_none()
        && request.profile_id.is_none()
        && request.delivery_harnesses.is_none()
    {
        return Err(ApiError::from(HubError::Validation(
            "at least one of max_concurrency, profile_id, delivery_harnesses is required".into(),
        )));
    }
    let profile = match request.profile_id.as_deref() {
        Some(requested) => Some(resolve_workflow_profile(&state, requested)?),
        None => None,
    };
    let delivery_harnesses = request
        .delivery_harnesses
        .map(|list| {
            let normalized = SeatPrefs::normalize_tech_leads(list);
            if normalized.is_empty() {
                Err(ApiError::bad_request(
                    "delivery_harnesses must contain at least one harness",
                ))
            } else {
                Ok(normalized)
            }
        })
        .transpose()?;
    let max_concurrency = request.max_concurrency;
    let has_routing = profile.is_some() || delivery_harnesses.is_some();
    let initiative = state
        .with_hub(move |hub| {
            let mut updated = None;
            if let Some(max_concurrency) = max_concurrency {
                updated = Some(hub.update_max_concurrency(id, max_concurrency)?);
            }
            if has_routing {
                updated = Some(hub.update_initiative_routing(id, profile, delivery_harnesses)?);
            }
            updated.ok_or_else(|| {
                HubError::Validation(
                    "at least one of max_concurrency, profile_id, delivery_harnesses is required"
                        .into(),
                )
            })
        })
        .await?;
    Ok(Json(initiative))
}

pub(crate) async fn lock_blueprint(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let initiative = state.with_hub(move |hub| hub.lock_blueprint(id)).await?;
    Ok(Json(initiative))
}

pub(crate) async fn update_blueprint(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = UpdateBlueprintRequest::parse(&body)?;
    let seat = match request.seat.as_deref() {
        Some(seat) => parse_seat(seat)?,
        None => Seat::Architect,
    };
    let blueprint_markdown = request.blueprint_markdown;
    let initiative = state
        .with_hub(move |hub| hub.update_blueprint(id, seat, blueprint_markdown))
        .await?;
    Ok(Json(initiative))
}

pub(crate) async fn complete_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let mut initiative = operations::complete_initiative(&state, id).await?;
    let cache = state.main_merge_cache();
    let initiative = tokio::task::spawn_blocking(move || {
        cache.probe_initiative(&mut initiative);
        initiative
    })
    .await
    .map_err(|error| ApiError::internal(format!("blocking operation failed: {error}")))?;
    Ok(Json(initiative))
}

pub(crate) async fn cancel_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let initiative = operations::cancel_initiative(&state, id).await?;
    Ok(Json(initiative))
}

pub(crate) async fn pause_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let initiative = state.with_hub(move |hub| hub.pause_initiative(id)).await?;
    Ok(Json(initiative))
}

pub(crate) async fn resume_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Initiative>, ApiError> {
    let id = parse_id(&raw_id)?;
    let initiative = state.with_hub(move |hub| hub.resume_initiative(id)).await?;
    Ok(Json(initiative))
}

#[derive(Debug, Serialize)]
pub(crate) struct CleanupResponse {
    initiative_id: i64,
    removed_worktrees: Vec<String>,
    removed_branches: Vec<String>,
    cleared_bindings: usize,
    pruned: bool,
}

impl CleanupResponse {
    fn from_report(initiative_id: i64, report: CleanupReport) -> Self {
        Self {
            initiative_id,
            removed_worktrees: report
                .removed_worktrees
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            removed_branches: report.removed_branches,
            cleared_bindings: report.cleared_bindings,
            pruned: report.pruned,
        }
    }
}

pub(crate) async fn cleanup_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<CleanupResponse>, ApiError> {
    let id = parse_id(&raw_id)?;
    let report = operations::cleanup_initiative(&state, id).await?;
    Ok(Json(CleanupResponse::from_report(id, report)))
}

#[derive(Debug, Serialize)]
pub(crate) struct DshSessionsCleanupResponse {
    dispatched: bool,
    initiative_id: i64,
    initiative_code: String,
    action: String,
    session_count: usize,
    work_package_count: usize,
    completed: bool,
    timed_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    requested: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    succeeded: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    results: Option<Vec<serde_json::Value>>,
}

/// Maximum time `POST .../dsh-sessions/cleanup` waits for the bridge receipt
/// when the caller supplies a larger `wait_ms` (blueprint contract §3.1).
const DSH_CLEANUP_MAX_WAIT_MS: u64 = 30_000;

/// Monotonic suffix that keeps `request_id` unique even for two requests
/// generated in the same millisecond.
static DSH_CLEANUP_REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_dsh_cleanup_request_id() -> String {
    let millis = crate::model::now_millis();
    let seq = DSH_CLEANUP_REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("dsh-cleanup-{millis}-{seq}")
}

/// Optional `wait_ms` wait budget of a cleanup request. Parsed alongside the
/// legacy `input::DshSessionsCleanupRequest` because `input.rs` is outside
/// this work package's write scope; the JSON contract is unchanged (the legacy
/// parser ignores unknown fields).
#[derive(Debug, Deserialize, Default)]
struct DshSessionsCleanupWait {
    #[serde(default)]
    wait_ms: Option<u64>,
}

/// Removes a registered cleanup waiter when the handler is dropped before a
/// response (for example the HTTP client disconnects while waiting), so
/// cancelled requests cannot leak entries in the waiter map.
struct DshCleanupWaiterGuard {
    state: AppState,
    request_id: String,
    armed: bool,
}

impl DshCleanupWaiterGuard {
    fn new(state: AppState, request_id: String) -> Self {
        Self {
            state,
            request_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DshCleanupWaiterGuard {
    fn drop(&mut self) {
        if self.armed {
            self.state.cancel_dsh_cleanup_waiter(&self.request_id);
        }
    }
}

pub(crate) async fn cleanup_dsh_sessions(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<DshSessionsCleanupResponse>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = DshSessionsCleanupRequest::parse(&body)?;
    let wait_request: DshSessionsCleanupWait = parse_body(&body)?;
    let action = request.action.trim().to_ascii_lowercase();
    if action != "archive" && action != "delete" {
        return Err(ApiError::from(HubError::Validation(format!(
            "action must be archive or delete, got {:?}",
            request.action
        ))));
    }
    let wait_ms = wait_request
        .wait_ms
        .unwrap_or(0)
        .min(DSH_CLEANUP_MAX_WAIT_MS);
    let (initiative, session_ids, work_package_codes) = state
        .with_read(move |hub| {
            let initiative = hub.get_initiative(id)?;
            if !matches!(
                initiative.status,
                crate::InitiativeStatus::Completed | crate::InitiativeStatus::Cancelled
            ) {
                return Err(HubError::Validation(format!(
                    "initiative {} must be COMPLETED or CANCELLED before cleaning DSH sessions (current: {})",
                    initiative.code, initiative.status
                )));
            }
            let packages = hub.list_work_packages(id)?;
            let mut work_package_codes = Vec::with_capacity(packages.len());
            let mut session_ids = Vec::new();
            for package in packages {
                work_package_codes.push(package.code.clone());
                for session in hub.list_sessions(package.id)? {
                    let is_dsh = session.harness.eq_ignore_ascii_case("dsh")
                        || session.session_id.starts_with("hub-wp-");
                    if is_dsh && !session_ids.contains(&session.session_id) {
                        session_ids.push(session.session_id);
                    }
                }
            }
            Ok((initiative, session_ids, work_package_codes))
        })
        .await?;

    let dsh_online = state
        .sse_subscribers_by_client()
        .get("dsh_bridge")
        .copied()
        .unwrap_or(0);
    if dsh_online == 0 {
        return Err(ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "dsh_bridge_offline",
            "DSH 桥接当前离线，请打开 DSH Desktop 后重试，或在 DSH 设置 → Agent Hub 桥接中批量清理",
        ));
    }

    let session_count = session_ids.len();
    let work_package_count = work_package_codes.len();
    let initiative_code = initiative.code.clone();
    let request_id = next_dsh_cleanup_request_id();
    // Register the waiter before publishing so a fast bridge receipt can
    // never race ahead of the oneshot registration.
    let waiter = (wait_ms > 0).then(|| {
        let receiver = state.register_dsh_cleanup_waiter(request_id.clone());
        let guard = DshCleanupWaiterGuard::new(state.clone(), request_id.clone());
        (receiver, guard)
    });
    let command = DshSessionsCleanupCommand {
        initiative_id: initiative.id,
        initiative_code: initiative_code.clone(),
        action: action.clone(),
        session_ids,
        work_package_codes,
        request_id: Some(request_id.clone()),
    };
    state.publish_dsh_cleanup(&command);
    if let Some((receiver, mut waiter_guard)) = waiter {
        match tokio::time::timeout(Duration::from_millis(wait_ms), receiver).await {
            Ok(Ok(receipt)) => {
                waiter_guard.disarm();
                return Ok(Json(DshSessionsCleanupResponse {
                    dispatched: true,
                    initiative_id: initiative.id,
                    initiative_code,
                    action,
                    session_count,
                    work_package_count,
                    completed: true,
                    timed_out: false,
                    requested: Some(receipt.requested),
                    succeeded: Some(receipt.succeeded),
                    skipped: Some(receipt.skipped),
                    failed: Some(receipt.failed),
                    results: Some(receipt.results),
                }));
            }
            Ok(Err(_)) | Err(_) => {
                waiter_guard.disarm();
                state.cancel_dsh_cleanup_waiter(&request_id);
                return Ok(Json(DshSessionsCleanupResponse {
                    dispatched: true,
                    initiative_id: initiative.id,
                    initiative_code,
                    action,
                    session_count,
                    work_package_count,
                    completed: false,
                    timed_out: true,
                    requested: None,
                    succeeded: None,
                    skipped: None,
                    failed: None,
                    results: None,
                }));
            }
        }
    }
    Ok(Json(DshSessionsCleanupResponse {
        dispatched: true,
        initiative_id: initiative.id,
        initiative_code,
        action,
        session_count,
        work_package_count,
        completed: false,
        timed_out: false,
        requested: None,
        succeeded: None,
        skipped: None,
        failed: None,
        results: None,
    }))
}

#[derive(Debug, Serialize)]
pub(crate) struct DshSessionsCleanupResultAck {
    accepted: bool,
}

/// Receive the bridge's cleanup receipt and wake the matching `wait_ms`
/// waiter. Unknown or expired `request_id`s still answer `200` with
/// `accepted: false` (contract §3.1), so a late bridge report never errors.
pub(crate) async fn dsh_sessions_cleanup_result(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<DshSessionsCleanupResultAck>, ApiError> {
    let mut receipt: DshSessionsCleanupReceipt = parse_body(&body)?;
    let request_id = receipt.request_id.trim().to_owned();
    if request_id.is_empty() {
        return Err(ApiError::bad_request("request_id must not be empty"));
    }
    receipt.request_id = request_id;
    let accepted = state.resolve_dsh_cleanup_waiter(receipt);
    Ok(Json(DshSessionsCleanupResultAck { accepted }))
}

pub(crate) async fn create_work_packages(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Vec<WorkPackage>>, ApiError> {
    let id = parse_id(&raw_id)?;
    let packages: Vec<NewWorkPackage> = parse_work_packages(&body)?;
    let created = state
        .with_hub(move |hub| hub.create_work_packages(id, packages))
        .await?;
    Ok(Json(created))
}

pub(crate) async fn list_work_packages_for_initiative(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Vec<WorkPackage>>, ApiError> {
    let id = parse_id(&raw_id)?;
    let packages = state
        .with_read(move |hub| hub.list_work_packages(id))
        .await?;
    Ok(Json(packages))
}

pub(crate) async fn list_all_work_packages(
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<WorkPackage>>, ApiError> {
    let mut initiative_id = None;
    for (key, value) in form_urlencoded::parse(raw_query.as_deref().unwrap_or("").as_bytes()) {
        if matches!(key.as_ref(), "initiative" | "initiative_id") {
            initiative_id = Some(parse_id(&value)?);
        }
    }
    let packages = state
        .with_read(move |hub| {
            Ok(match initiative_id {
                Some(id) => hub.list_work_packages(id)?,
                None => hub.list_all_work_packages()?,
            })
        })
        .await?;
    Ok(Json(packages))
}

pub(crate) async fn get_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<WorkPackage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let package = state.with_read(move |hub| hub.get_work_package(id)).await?;
    Ok(Json(package))
}

/// Optional claim body. An empty body, `{}` or a missing/null `harness` field
/// all keep the legacy behaviour (`claimed_harness = NULL`).
#[derive(Debug, Default, Deserialize)]
struct ClaimRequest {
    #[serde(default)]
    harness: Option<String>,
}

impl ClaimRequest {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        let request: Self = parse_body(body)?;
        Ok(Self {
            harness: request
                .harness
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
        })
    }
}

pub(crate) async fn claim_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<WorkPackage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = ClaimRequest::parse(&body)?;
    let claimed = operations::claim(&state, id, request.harness.as_deref()).await?;
    Ok(Json(claimed))
}

pub(crate) async fn pause_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<WorkPackage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let package = state
        .with_hub(move |hub| hub.pause_work_package(id))
        .await?;
    Ok(Json(package))
}

pub(crate) async fn resume_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<WorkPackage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let package = state
        .with_hub(move |hub| hub.resume_work_package(id))
        .await?;
    Ok(Json(package))
}

#[derive(Debug, Serialize)]
pub(crate) struct SubmitResponse {
    #[serde(flatten)]
    work_package: WorkPackage,
    outcome: &'static str,
    evidence: GateEvidence,
    decision: Option<Decision>,
}

pub(crate) async fn submit_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<SubmitResponse>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = SubmitRequest::parse(&body)?;
    let summary = request.summary;
    let outcome = operations::submit(&state, id, &summary).await?;
    let (work_package, evidence, decision, label) = match outcome {
        GateOutcome::Passed {
            work_package,
            evidence,
        } => (work_package, evidence, None, "passed"),
        GateOutcome::Failed {
            work_package,
            evidence,
            decision,
        } => (work_package, evidence, decision, "failed"),
    };
    Ok(Json(SubmitResponse {
        work_package,
        outcome: label,
        evidence,
        decision,
    }))
}

#[derive(Debug, Serialize)]
pub(crate) struct MergeReport {
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct ReviewResponse {
    #[serde(flatten)]
    work_package: WorkPackage,
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge: Option<MergeReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cleanup_warning: Option<String>,
    decision: Option<Decision>,
    architect_review_count: u32,
    architect_rotate_hint: bool,
}

fn review_merge_report(merge: Option<MergeCompletion>) -> Option<MergeReport> {
    merge.map(|merge| match merge {
        MergeCompletion::Merged => MergeReport {
            outcome: "merged",
            detail: None,
        },
        MergeCompletion::Conflict { detail } => MergeReport {
            outcome: "conflict",
            detail: Some(detail),
        },
    })
}

pub(crate) async fn review_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<ReviewResponse>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = ReviewRequest::parse(&body)?;
    let approve = request.approve_flag()?;
    let comment = request.comment;
    if approve {
        let approved = operations::approve_review(&state, id, &comment).await?;
        let (architect_review_count, architect_rotate_hint) = state
            .with_read(|hub| hub.architect_review_progress())
            .await?;
        Ok(Json(ReviewResponse {
            work_package: approved.work_package,
            action: "approved",
            merge: review_merge_report(approved.merge),
            cleanup_warning: approved.cleanup_warning,
            decision: approved.decision,
            architect_review_count,
            architect_rotate_hint,
        }))
    } else {
        let (work_package, decision, (architect_review_count, architect_rotate_hint)) = state
            .with_hub(move |hub| {
                let work_package = hub.review_reject(id, &comment)?;
                let decision = if work_package.status == WorkPackageStatus::BlockedOnHuman {
                    hub.open_decision_for_work_package(id)?
                } else {
                    None
                };
                let progress = hub.architect_review_progress()?;
                Ok((work_package, decision, progress))
            })
            .await?;
        Ok(Json(ReviewResponse {
            work_package,
            action: "rejected",
            merge: None,
            cleanup_warning: None,
            decision,
            architect_review_count,
            architect_rotate_hint,
        }))
    }
}

pub(crate) async fn escalate_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Decision>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = EscalateRequest::parse(&body)?;
    let escalation = request.escalation()?;
    let decision = state
        .with_hub(move |hub| {
            Ok(match escalation {
                Escalation::Blueprint {
                    seat,
                    background,
                    options,
                    architect_advice,
                } => hub.escalate_blueprint(id, seat, &background, options, &architect_advice)?,
                Escalation::ExecutionAnomaly { anomaly, detail } => {
                    hub.report_execution_anomaly(id, anomaly, &detail)?
                }
                Escalation::HighRisk { reason } => hub.mark_high_risk(id, &reason)?,
            })
        })
        .await?;
    Ok(Json(decision))
}

pub(crate) async fn heartbeat_work_package(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<WorkPackage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let package = state.with_hub(move |hub| hub.record_heartbeat(id)).await?;
    Ok(Json(package))
}

pub(crate) async fn upsert_session(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<SessionRecord>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = SessionRequest::parse(&body)?;
    let operation = request.operation()?;
    let record = state
        .with_hub(move |hub| {
            Ok(match operation {
                SessionOperation::Register {
                    harness,
                    session_id,
                    seat,
                    token_used,
                } => hub.register_session(id, &harness, &session_id, seat, token_used)?,
                SessionOperation::UpdateUsage {
                    session_id,
                    token_used,
                } => hub.update_session_usage(id, &session_id, token_used)?,
                SessionOperation::Rotate { session_id } => hub.rotate_session(id, &session_id)?,
            })
        })
        .await?;
    Ok(Json(record))
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionsResponse {
    sessions: Vec<SessionRecord>,
    should_rotate: bool,
}

pub(crate) async fn get_sessions(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<SessionsResponse>, ApiError> {
    let id = parse_id(&raw_id)?;
    let response = state
        .with_read(move |hub| {
            let sessions = hub.list_sessions(id)?;
            let should_rotate = hub.should_rotate_session(id)?;
            Ok(SessionsResponse {
                sessions,
                should_rotate,
            })
        })
        .await?;
    Ok(Json(response))
}

fn query_sessions(
    hub: &Hub,
    status: Option<SessionStatus>,
) -> Result<Vec<SessionRecord>, HubError> {
    let mut statement = hub.conn.prepare_cached(
        "SELECT work_package_id, seq, harness, session_id, seat, status, token_used,
                rounds_in_session, started_at, ended_at
           FROM session_chain
          WHERE (?1 IS NULL OR status = ?1)
          ORDER BY work_package_id, seq",
    )?;
    let rows = statement.query_map(
        params![status.map(SessionStatus::as_str)],
        crate::hub::map_session_row,
    )?;
    let mut sessions = Vec::new();
    for row in rows {
        sessions.push(row?);
    }
    Ok(sessions)
}

/// Collection-level session lookup used by the DSH bridge to reverse-bind a
/// caller without scanning every work package. `status` is optional; the
/// bridge asks for `?status=ACTIVE`.
pub(crate) async fn list_sessions(
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<SessionRecord>>, ApiError> {
    let mut status = None;
    for (key, value) in form_urlencoded::parse(raw_query.as_deref().unwrap_or("").as_bytes()) {
        if key == "status" {
            let token = value.trim().to_ascii_uppercase();
            status = Some(SessionStatus::parse(&token).map_err(|_| {
                ApiError::bad_request(format!(
                    "status must be ACTIVE, ROTATED, FAILED, or CANCELLED, got {value:?}"
                ))
            })?);
        }
    }
    let sessions = state
        .with_read(move |hub| query_sessions(hub, status))
        .await?;
    Ok(Json(sessions))
}

pub(crate) async fn create_handoff(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Handoff>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = HandoffRequest::parse(&body)?;
    let handoff = state
        .with_hub(move |hub| hub.save_handoff(id, request.into_model()))
        .await?;
    Ok(Json(handoff))
}

pub(crate) async fn list_handoffs(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Vec<Handoff>>, ApiError> {
    let id = parse_id(&raw_id)?;
    let handoffs = state.with_read(move |hub| hub.list_handoffs(id)).await?;
    Ok(Json(handoffs))
}

pub(crate) async fn latest_handoff(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<Handoff>, ApiError> {
    let id = parse_id(&raw_id)?;
    let handoff = state.with_read(move |hub| hub.latest_handoff(id)).await?;
    let handoff =
        handoff.ok_or_else(|| ApiError::not_found(format!("work package {id} has no handoff")))?;
    Ok(Json(handoff))
}

pub(crate) async fn initiative_timeline(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<TimelineEventJson>>, ApiError> {
    let id = parse_id(&raw_id)?;
    let (limit, before_id) = parse_timeline_pagination(raw_query.as_deref())?;
    let events = state
        .with_read(move |hub| hub.list_timeline_events_page(id, limit, before_id))
        .await?;
    Ok(Json(events))
}

pub(crate) async fn work_package_timeline(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<TimelineEventJson>>, ApiError> {
    let id = parse_id(&raw_id)?;
    let (limit, before_id) = parse_timeline_pagination(raw_query.as_deref())?;
    let events = state
        .with_read(move |hub| hub.timeline_for_work_package_page(id, limit, before_id))
        .await?;
    Ok(Json(events))
}

fn parse_timeline_pagination(
    raw_query: Option<&str>,
) -> Result<(Option<u32>, Option<i64>), ApiError> {
    let mut limit = None;
    let mut before_id = None;
    for (key, value) in form_urlencoded::parse(raw_query.unwrap_or("").as_bytes()) {
        match key.as_ref() {
            "limit" => {
                let parsed = value
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| ApiError::bad_request(format!("invalid limit: {value:?}")))?;
                if parsed == 0 {
                    return Err(ApiError::bad_request("limit must be greater than zero"));
                }
                limit = Some(parsed);
            }
            "before_id" => {
                let parsed = value
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| ApiError::bad_request(format!("invalid before_id: {value:?}")))?;
                if parsed < 0 {
                    return Err(ApiError::bad_request(
                        "before_id must be a non-negative integer",
                    ));
                }
                before_id = Some(parsed);
            }
            _ => {}
        }
    }
    Ok((limit, before_id))
}

pub(crate) async fn list_decisions(
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<Vec<Decision>>, ApiError> {
    let mut work_package_id = None;
    let mut status = None;
    let mut owner_tier = None;
    for (key, value) in form_urlencoded::parse(raw_query.as_deref().unwrap_or("").as_bytes()) {
        match key.as_ref() {
            "work_package" | "work_package_id" => work_package_id = Some(parse_id(&value)?),
            "status" => {
                let token = value.trim().to_ascii_uppercase();
                status = Some(DecisionStatus::parse(&token).map_err(|_| {
                    ApiError::bad_request(format!("status must be OPEN or RESOLVED, got {value:?}"))
                })?);
            }
            "owner_tier" => {
                let token = value.trim().to_ascii_uppercase();
                owner_tier = Some(OwnerTier::parse(&token).map_err(|_| {
                    ApiError::bad_request(format!(
                        "owner_tier must be HUMAN or ARCHITECT, got {value:?}"
                    ))
                })?);
            }
            _ => {}
        }
    }
    let decisions = state
        .with_read(move |hub| hub.list_decisions_filtered(work_package_id, status, owner_tier))
        .await?;
    Ok(Json(decisions))
}

fn is_mcp_architect_client(headers: &HeaderMap) -> bool {
    headers
        .get(CLIENT_KIND_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case(MCP_ARCHITECT_CLIENT))
}

pub(crate) async fn resolve_decision(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Decision>, ApiError> {
    if is_mcp_architect_client(&headers) {
        return Err(ApiError::forbidden(
            "the mcp-architect client may not use the owner decision route; use /api/decisions/{id}/architect-resolve or /api/decisions/{id}/escalate",
        ));
    }
    let id = parse_id(&raw_id)?;
    let request = ResolveDecisionRequest::parse(&body)?;
    let action = request.resolution_action()?;
    let comment = request.comment;
    let decision = state
        .with_hub(move |hub| hub.resolve_decision(id, action, comment.as_deref()))
        .await?;
    Ok(Json(decision))
}

pub(crate) async fn architect_resolve_decision(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Decision>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = ResolveDecisionRequest::parse(&body)?;
    let action = request.resolution_action()?;
    let comment = request.comment;
    let decision = state
        .with_hub(move |hub| hub.architect_resolve_decision(id, action, comment.as_deref()))
        .await?;
    Ok(Json(decision))
}

#[derive(Debug, Deserialize, Default)]
struct HumanBriefPayload {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    impact: Option<String>,
    #[serde(default)]
    why_human: Option<String>,
    #[serde(default)]
    option_effects: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
struct DecisionEscalateRequest {
    #[serde(default)]
    human_brief: Option<HumanBriefPayload>,
    #[serde(default, alias = "summary")]
    human_summary: Option<String>,
    #[serde(default)]
    impact: Option<String>,
    #[serde(default)]
    why_human: Option<String>,
    #[serde(default)]
    option_effects: Option<serde_json::Value>,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    architect_advice: Option<String>,
    #[serde(default)]
    comment: Option<String>,
}

impl DecisionEscalateRequest {
    fn into_input(self) -> HumanEscalationInput {
        let nested = self.human_brief.unwrap_or_default();
        HumanEscalationInput {
            summary: self.human_summary.or(nested.summary),
            impact: self.impact.or(nested.impact),
            why_human: self.why_human.or(nested.why_human),
            option_effects: self.option_effects.or(nested.option_effects),
            options: self.options,
            architect_advice: self.architect_advice,
            comment: self.comment,
        }
    }
}

pub(crate) async fn escalate_decision(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> Result<Json<Decision>, ApiError> {
    let id = parse_id(&raw_id)?;
    let request = parse_body::<DecisionEscalateRequest>(&body)?;
    let input = request.into_input();
    let decision = state
        .with_hub(move |hub| hub.escalate_decision_to_human(id, input))
        .await?;
    Ok(Json(decision))
}

pub(crate) async fn get_config(
    State(state): State<AppState>,
) -> Result<Json<HubConfig>, ApiError> {
    let config = state.with_read(|hub| Ok(hub.config().clone())).await?;
    Ok(Json(config))
}

pub(crate) async fn patch_config(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<HubConfig>, ApiError> {
    let patch = parse_body::<RuntimeConfigPatch>(&body)?;
    let config = state.update_runtime_config(patch).await?;
    Ok(Json(config))
}

pub(crate) async fn report_usage(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<UsageLedgerEntry>, ApiError> {
    let report = parse_body::<UsageReport>(&body)?;
    let entry = state
        .with_hub(move |hub| hub.report_usage(report))
        .await?;
    Ok(Json(entry))
}

pub(crate) async fn initiative_usage(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<InitiativeUsage>, ApiError> {
    let id = parse_id(&raw_id)?;
    let usage = state
        .with_read(move |hub| hub.initiative_usage(id))
        .await?;
    Ok(Json(usage))
}

pub(crate) async fn sync_architect_usage(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<SyncArchitectResult>, ApiError> {
    let request = parse_body::<SyncArchitectRequest>(&body)?;
    let brain_dir = state
        .antigravity_brain_dir()
        .map(std::path::Path::to_path_buf);
    let result = state
        .with_hub(move |hub| match brain_dir.as_deref() {
            Some(dir) => hub.sync_architect_usage_at(
                request.initiative_id,
                request.conversation_id.as_deref(),
                dir,
            ),
            None => {
                hub.sync_architect_usage(request.initiative_id, request.conversation_id.as_deref())
            }
        })
        .await?;
    Ok(Json(result))
}

#[derive(Debug, Serialize)]
pub(crate) struct ControlResponse {
    globally_paused: bool,
    changed_initiatives: Vec<Initiative>,
}

pub(crate) async fn pause_all(
    State(state): State<AppState>,
) -> Result<Json<ControlResponse>, ApiError> {
    let changed = state.with_hub(move |hub| hub.pause_all()).await?;
    Ok(Json(ControlResponse {
        globally_paused: true,
        changed_initiatives: changed,
    }))
}

pub(crate) async fn resume_all(
    State(state): State<AppState>,
) -> Result<Json<ControlResponse>, ApiError> {
    let changed = state.with_hub(move |hub| hub.resume_all()).await?;
    Ok(Json(ControlResponse {
        globally_paused: false,
        changed_initiatives: changed,
    }))
}

pub(crate) async fn status(
    State(state): State<AppState>,
) -> Result<Json<StatusResponse>, ApiError> {
    let (summary, architect_review_count, architect_rotate_hint) = state
        .with_read(move |hub| {
            let summary = hub.status_summary()?;
            let (architect_review_count, architect_rotate_hint) =
                hub.architect_review_progress()?;
            Ok((summary, architect_review_count, architect_rotate_hint))
        })
        .await?;
    Ok(Json(StatusResponse {
        summary,
        sse_subscribers: state.sse_subscribers(),
        sse_subscribers_by_client: state.sse_subscribers_by_client(),
        architect_review_count,
        architect_rotate_hint,
    }))
}

pub(crate) async fn method_not_allowed() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed for this route",
    )
}

pub(crate) async fn not_found() -> ApiError {
    ApiError::not_found("route not found")
}
