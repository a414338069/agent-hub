//! Harness assembly HTTP endpoints and the desktop write gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use url::form_urlencoded;

use super::{ApiError, AppState, ServerOptions, input::parse_body, state::SseSubscribersByClient};
use crate::harness::adapters::{
    validate_claude_config_dir, validate_codex_home, validate_pi_agent_dir,
};
use crate::harness::{
    ApplyOutcome, ChangePlan, HarnessEnv, HarnessError, HarnessId, HarnessStatus, RunnerConfig,
    SeatPrefs, SeatRole, UninstallOutcome, WorkflowProfile, apply as apply_harness, load_prefs,
    plan_apply, probe, save_prefs, uninstall as uninstall_harness, validate_dsh_home,
};

const TOKEN_HEADER: &str = "x-agent-hub-desktop-token";
const ORIGIN_HEADER: &str = "origin";

#[derive(Debug, Deserialize)]
struct ApplyRequest {
    harness: HarnessId,
    seat: SeatRole,
    #[serde(default)]
    dsh_home: Option<String>,
}

impl ApplyRequest {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize)]
struct UninstallRequest {
    harness: HarnessId,
    #[serde(default)]
    seat: Option<SeatRole>,
    #[serde(default)]
    dsh_home: Option<String>,
}

impl UninstallRequest {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize)]
struct SeatsRequest {
    architect: HarnessId,
    /// Legacy single delivery-seat field; kept for older clients.
    #[serde(default)]
    tech_lead: Option<HarnessId>,
    /// New delivery-seat pool (at least one harness). Wins over `tech_lead`.
    #[serde(default)]
    tech_leads: Option<Vec<HarnessId>>,
    #[serde(default)]
    dsh_home: Option<String>,
    #[serde(default)]
    pi_agent_dir: Option<String>,
    #[serde(default)]
    codex_home: Option<String>,
    #[serde(default)]
    claude_config_dir: Option<String>,
    #[serde(default)]
    runner_configs: Option<BTreeMap<HarnessId, RunnerConfig>>,
    /// Optional full profile list; when provided it replaces the stored
    /// profiles, when omitted custom profiles already stored are preserved.
    #[serde(default)]
    profiles: Option<Vec<WorkflowProfile>>,
}

impl SeatsRequest {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProfilesRequest {
    List(Vec<WorkflowProfile>),
    Object { profiles: Vec<WorkflowProfile> },
}

impl ProfilesRequest {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    fn into_profiles(self) -> Vec<WorkflowProfile> {
        match self {
            ProfilesRequest::List(profiles) => profiles,
            ProfilesRequest::Object { profiles } => profiles,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct HarnessSeatsPayload {
    architect: HarnessId,
    /// Mirror of `tech_leads[0]` for older clients.
    tech_lead: HarnessId,
    tech_leads: Vec<HarnessId>,
    profiles: Vec<WorkflowProfile>,
    dsh_home: Option<PathBuf>,
    pi_agent_dir: Option<PathBuf>,
    codex_home: Option<PathBuf>,
    claude_config_dir: Option<PathBuf>,
    runner_configs: BTreeMap<HarnessId, RunnerConfig>,
}

/// One entry of the harness status list. Healthy entries keep the exact
/// existing HarnessStatus JSON shape. A single unreadable config degrades only
/// its own entry, leaving the other endpoints and the HTTP envelope usable.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum HarnessStatusEntry {
    Ready(HarnessStatus),
    Failed(HarnessProbeFailure),
}

#[derive(Debug, Serialize)]
struct HarnessProbeFailure {
    harness: HarnessId,
    label: &'static str,
    status: &'static str,
    error: String,
    message: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct HarnessStatusPayload {
    write_enabled: bool,
    hub_url: String,
    cli_path: PathBuf,
    cli_exists: bool,
    node_path: Option<PathBuf>,
    codex_home: PathBuf,
    claude_config_dir: PathBuf,
    sse_subscribers: usize,
    sse_subscribers_by_client: SseSubscribersByClient,
    seats: HarnessSeatsPayload,
    harnesses: Vec<HarnessStatusEntry>,
}

fn probe_all_isolated(env: &HarnessEnv, dsh_home: Option<&Path>) -> Vec<HarnessStatusEntry> {
    HarnessId::ALL
        .iter()
        .map(|id| match probe(env, *id, dsh_home) {
            Ok(status) => HarnessStatusEntry::Ready(status),
            Err(error) => {
                let message = error.to_string();
                HarnessStatusEntry::Failed(HarnessProbeFailure {
                    harness: *id,
                    label: id.label(),
                    status: "error",
                    error: message.clone(),
                    message,
                })
            }
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub(crate) struct SaveSeatsPayload {
    seats: HarnessSeatsPayload,
    prefs_path: PathBuf,
}

#[derive(Debug, Serialize)]
pub(crate) struct ProfilesPayload {
    profiles: Vec<WorkflowProfile>,
    seats: HarnessSeatsPayload,
    prefs_path: PathBuf,
}

#[derive(Debug, Serialize)]
pub(crate) struct ApplyHarnessPayload {
    #[serde(flatten)]
    outcome: ApplyOutcome,
    status: HarnessStatusPayload,
}

#[derive(Debug, Serialize)]
pub(crate) struct UninstallHarnessPayload {
    #[serde(flatten)]
    outcome: UninstallOutcome,
    status: HarnessStatusPayload,
}

struct ResolvedRequestEnv {
    env: HarnessEnv,
    cli_exists: bool,
    prefs: SeatPrefs,
    effective_dsh_home: Option<PathBuf>,
    effective_pi_agent_dir: PathBuf,
}

fn resolve_request_env(state: &AppState, explicit_dsh_home: Option<PathBuf>) -> ResolvedRequestEnv {
    let (mut env, cli_exists) = state.harness_env(explicit_dsh_home.clone());
    let prefs = load_prefs(&env.prefs_path);
    let effective_dsh_home = explicit_dsh_home
        .or_else(|| prefs.dsh_home.clone())
        .or_else(|| env.dsh_home.clone());
    // Explicit `pi_agent_dir` preference wins over PI_CODING_AGENT_DIR and the
    // `<home>/.pi/agent` fallback already resolved into the environment.
    let effective_pi_agent_dir = prefs
        .pi_agent_dir
        .clone()
        .unwrap_or_else(|| env.pi_agent_dir.clone());
    env.pi_agent_dir = effective_pi_agent_dir.clone();
    // Explicit directory preferences win over CODEX_HOME / CLAUDE_CONFIG_DIR
    // and the `<home>` fallbacks already resolved into the environment.
    env.codex_home = prefs
        .codex_home
        .clone()
        .unwrap_or_else(|| env.codex_home.clone());
    if let Some(dir) = prefs.claude_config_dir.clone() {
        env.claude_config_dir = dir;
        env.claude_config_dir_custom = true;
    }
    ResolvedRequestEnv {
        env,
        cli_exists,
        prefs,
        effective_dsh_home,
        effective_pi_agent_dir,
    }
}

fn build_status(
    state: &AppState,
    resolved: &ResolvedRequestEnv,
    effective_dsh_home: Option<&Path>,
) -> HarnessStatusPayload {
    let harnesses = probe_all_isolated(&resolved.env, effective_dsh_home);
    let tech_leads = resolved.prefs.effective_tech_leads();
    let tech_lead = tech_leads
        .first()
        .copied()
        .unwrap_or(resolved.prefs.tech_lead);
    let profiles = resolved.prefs.effective_profiles();
    HarnessStatusPayload {
        write_enabled: state.options().desktop_write_token.is_some(),
        hub_url: resolved.env.hub_url.clone(),
        cli_path: resolved.env.cli_path.clone(),
        cli_exists: resolved.cli_exists,
        node_path: resolved.env.node_path.clone(),
        codex_home: resolved.env.codex_home.clone(),
        claude_config_dir: resolved.env.claude_config_dir.clone(),
        sse_subscribers: state.sse_subscribers(),
        sse_subscribers_by_client: state.sse_subscribers_by_client(),
        seats: HarnessSeatsPayload {
            architect: resolved.prefs.effective_architect(),
            tech_lead,
            tech_leads,
            profiles,
            dsh_home: effective_dsh_home.map(Path::to_path_buf),
            pi_agent_dir: Some(resolved.effective_pi_agent_dir.clone()),
            codex_home: Some(resolved.env.codex_home.clone()),
            claude_config_dir: Some(resolved.env.claude_config_dir.clone()),
            runner_configs: resolved.prefs.runner_configs.clone(),
        },
        harnesses,
    }
}

fn parse_status_dsh_home(raw_query: Option<&str>) -> Result<Option<PathBuf>, ApiError> {
    let mut raw = None;
    for (key, value) in form_urlencoded::parse(raw_query.unwrap_or("").as_bytes()) {
        if key == "dsh_home" {
            raw = Some(value.into_owned());
        }
    }
    validate_dsh_home(raw.as_deref()).map_err(harness_error)
}

fn harness_error(error: HarnessError) -> ApiError {
    let message = error.to_string();
    match error {
        HarnessError::Validation(_) => ApiError::bad_request(message),
        HarnessError::InvalidConfig { .. } => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_harness_config", message)
        }
        HarnessError::Io { .. } => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "harness_io_error",
            message,
        ),
        HarnessError::Timestamp(_) => ApiError::internal(message),
    }
}

fn harness_task_join_error(error: tokio::task::JoinError) -> ApiError {
    ApiError::internal(format!("harness background task failed: {error}"))
}

pub(crate) async fn status(
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Result<Json<HarnessStatusPayload>, ApiError> {
    let explicit = parse_status_dsh_home(raw_query.as_deref())?;
    let payload = tokio::task::spawn_blocking(move || {
        let resolved = resolve_request_env(&state, explicit);
        let effective = resolved.effective_dsh_home.clone();
        build_status(&state, &resolved, effective.as_deref())
    })
    .await
    .map_err(harness_task_join_error)?;
    Ok(Json(payload))
}

fn stored_seats_payload(prefs: &SeatPrefs) -> HarnessSeatsPayload {
    let tech_leads = prefs.effective_tech_leads();
    let tech_lead = tech_leads.first().copied().unwrap_or(prefs.tech_lead);
    HarnessSeatsPayload {
        architect: prefs.effective_architect(),
        tech_lead,
        tech_leads,
        profiles: prefs.effective_profiles(),
        dsh_home: prefs.dsh_home.clone(),
        pi_agent_dir: prefs.pi_agent_dir.clone(),
        codex_home: prefs.codex_home.clone(),
        claude_config_dir: prefs.claude_config_dir.clone(),
        runner_configs: prefs.runner_configs.clone(),
    }
}

pub(crate) async fn get_seats(
    State(state): State<AppState>,
) -> Result<Json<SaveSeatsPayload>, ApiError> {
    let payload = tokio::task::spawn_blocking(move || {
        let (env, _) = state.harness_env(None);
        let prefs = load_prefs(&env.prefs_path);
        SaveSeatsPayload {
            seats: stored_seats_payload(&prefs),
            prefs_path: env.prefs_path,
        }
    })
    .await
    .map_err(harness_task_join_error)?;
    Ok(Json(payload))
}

pub(crate) async fn preview(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<ChangePlan>, ApiError> {
    let request = ApplyRequest::parse(&body)?;
    let explicit = validate_dsh_home(request.dsh_home.as_deref()).map_err(harness_error)?;
    let harness = request.harness;
    let seat = request.seat;
    let plan = tokio::task::spawn_blocking(move || -> Result<ChangePlan, ApiError> {
        let resolved = resolve_request_env(&state, explicit);
        plan_apply(
            &resolved.env,
            harness,
            seat,
            resolved.effective_dsh_home.as_deref(),
        )
        .map_err(harness_error)
    })
    .await
    .map_err(harness_task_join_error)??;
    Ok(Json(plan))
}

pub(crate) async fn save_seats(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SaveSeatsPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let request = SeatsRequest::parse(&body)?;
    let dsh_home = validate_dsh_home(request.dsh_home.as_deref()).map_err(harness_error)?;
    let pi_agent_dir =
        validate_pi_agent_dir(request.pi_agent_dir.as_deref()).map_err(harness_error)?;
    let codex_home = validate_codex_home(request.codex_home.as_deref()).map_err(harness_error)?;
    let claude_config_dir =
        validate_claude_config_dir(request.claude_config_dir.as_deref()).map_err(harness_error)?;
    let runner_configs =
        SeatPrefs::normalize_runner_configs(request.runner_configs.unwrap_or_default())
            .map_err(ApiError::bad_request)?;
    let architect = request.architect;
    // `tech_leads` (new array) wins over the legacy single `tech_lead`; when
    // only the legacy field is sent it becomes a one-element pool. At least
    // one delivery seat is mandatory.
    let tech_leads = match request.tech_leads {
        Some(leads) => leads,
        None => match request.tech_lead {
            Some(legacy) => vec![legacy],
            None => {
                return Err(ApiError::bad_request(
                    "tech_leads must contain at least one harness",
                ));
            }
        },
    };
    let mut prefs = SeatPrefs::with_tech_leads(architect, tech_leads, dsh_home, pi_agent_dir)
        .map_err(ApiError::bad_request)?;
    prefs.codex_home = codex_home;
    prefs.claude_config_dir = claude_config_dir;
    prefs.runner_configs = runner_configs;
    let requested_profiles = request.profiles;
    let reconcile_state = state.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<SaveSeatsPayload, ApiError> {
        let (env, _) = state.harness_env(None);
        if let Some(profiles) = requested_profiles {
            prefs = prefs
                .with_profiles(profiles)
                .map_err(ApiError::bad_request)?;
        } else {
            // Profiles live in their own layer: when the caller omitted them
            // and custom profiles are already stored, keep them instead of
            // resetting the assemblies while saving base directories/runners.
            let existing = load_prefs(&env.prefs_path);
            if !existing.profiles.is_empty() && !existing.profiles_are_legacy_default() {
                prefs = prefs
                    .with_profiles(existing.profiles)
                    .map_err(ApiError::bad_request)?;
            }
        }
        save_prefs(&env.prefs_path, &prefs).map_err(harness_error)?;
        Ok(SaveSeatsPayload {
            seats: stored_seats_payload(&prefs),
            prefs_path: env.prefs_path,
        })
    })
    .await
    .map_err(harness_task_join_error)??;
    reconcile_state.reconcile_runners().await;
    Ok(Json(payload))
}

pub(crate) async fn get_profiles(
    State(state): State<AppState>,
) -> Result<Json<ProfilesPayload>, ApiError> {
    let payload = tokio::task::spawn_blocking(move || {
        let (env, _) = state.harness_env(None);
        let prefs = load_prefs(&env.prefs_path);
        let seats = stored_seats_payload(&prefs);
        ProfilesPayload {
            profiles: seats.profiles.clone(),
            seats,
            prefs_path: env.prefs_path,
        }
    })
    .await
    .map_err(harness_task_join_error)?;
    Ok(Json(payload))
}

pub(crate) async fn save_profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ProfilesPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let request = ProfilesRequest::parse(&body)?;
    let profiles =
        SeatPrefs::normalize_profiles(request.into_profiles()).map_err(ApiError::bad_request)?;
    let reconcile_state = state.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<ProfilesPayload, ApiError> {
        let (env, _) = state.harness_env(None);
        let prefs = load_prefs(&env.prefs_path);
        let prefs = prefs
            .with_profiles(profiles)
            .map_err(ApiError::bad_request)?;
        save_prefs(&env.prefs_path, &prefs).map_err(harness_error)?;
        let seats = stored_seats_payload(&prefs);
        Ok(ProfilesPayload {
            profiles: seats.profiles.clone(),
            seats,
            prefs_path: env.prefs_path,
        })
    })
    .await
    .map_err(harness_task_join_error)??;
    reconcile_state.reconcile_runners().await;
    Ok(Json(payload))
}

pub(crate) async fn apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ApplyHarnessPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let request = ApplyRequest::parse(&body)?;
    let explicit = validate_dsh_home(request.dsh_home.as_deref()).map_err(harness_error)?;
    let harness = request.harness;
    let seat = request.seat;
    let reconcile_state = state.clone();
    let payload = tokio::task::spawn_blocking(move || -> Result<ApplyHarnessPayload, ApiError> {
        let resolved = resolve_request_env(&state, explicit);
        let effective = resolved.effective_dsh_home.clone();
        let outcome = apply_harness(&resolved.env, harness, seat, effective.as_deref())
            .map_err(harness_error)?;
        let status = build_status(&state, &resolved, effective.as_deref());
        Ok(ApplyHarnessPayload { outcome, status })
    })
    .await
    .map_err(harness_task_join_error)??;
    reconcile_state.reconcile_runners().await;
    Ok(Json(payload))
}

pub(crate) async fn uninstall(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<UninstallHarnessPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let request = UninstallRequest::parse(&body)?;
    let explicit = validate_dsh_home(request.dsh_home.as_deref()).map_err(harness_error)?;
    let harness = request.harness;
    let seat = request.seat;
    let reconcile_state = state.clone();
    let payload =
        tokio::task::spawn_blocking(move || -> Result<UninstallHarnessPayload, ApiError> {
            let resolved = resolve_request_env(&state, explicit);
            let effective = resolved.effective_dsh_home.clone();
            let outcome = uninstall_harness(&resolved.env, harness, seat, effective.as_deref())
                .map_err(harness_error)?;
            let status = build_status(&state, &resolved, effective.as_deref());
            Ok(UninstallHarnessPayload { outcome, status })
        })
        .await
        .map_err(harness_task_join_error)??;
    reconcile_state.reconcile_runners().await;
    Ok(Json(payload))
}

pub(crate) fn check_write_gate(
    options: &ServerOptions,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    let Some(expected) = options.desktop_write_token.as_deref() else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "desktop_write_disabled",
            "一键写入仅在桌面端内嵌模式下可用；请使用预览功能复制配置手动应用",
        ));
    };
    let provided = headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok());
    if !provided
        .is_some_and(|candidate| constant_time_eq(candidate.as_bytes(), expected.as_bytes()))
    {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "desktop_write_forbidden",
            "一键写入请求校验失败：桌面端令牌不匹配。",
        ));
    }
    let origin = headers
        .get(ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok());
    if origin != Some(options.hub_url.as_str()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "desktop_write_forbidden",
            "一键写入请求校验失败：请求来源不是本机桌面端主窗口。",
        ));
    }
    Ok(())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let max_len = left.len().max(right.len());
    let mut difference: u8 = 0;
    for index in 0..max_len {
        let left_byte = left.get(index).copied().unwrap_or(0);
        let right_byte = right.get(index).copied().unwrap_or(0);
        difference = difference.wrapping_add(left_byte ^ right_byte);
    }
    difference == 0 && left.len() == right.len()
}
