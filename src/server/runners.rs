//! Managed CLI runner HTTP endpoints: status, recent logs, manual restart
//! and pause/resume. Every write endpoint requires the desktop write token
//! and the same-origin `Origin` header, exactly like the harness endpoints.

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};

use super::harness::check_write_gate;
use super::{ApiError, AppState};
use crate::harness::HarnessId;
use crate::runner::{
    RunnerError, RunnerLogsPayload, RunnerSupervisor, RunnersStatusPayload, is_runner,
};

fn parse_runner_id(raw: &str) -> Result<HarnessId, ApiError> {
    match HarnessId::parse(raw).filter(|id| is_runner(*id)) {
        Some(id) => Ok(id),
        None => Err(ApiError::not_found(format!(
            "unknown managed runner: {raw}"
        ))),
    }
}

fn runner_error(error: RunnerError) -> ApiError {
    match error {
        RunnerError::UnknownRunner(message) => ApiError::not_found(message),
        RunnerError::Disabled => ApiError::conflict(
            "runners_disabled",
            "托管器在当前模式下已禁用（--smoke 或未启用桌面托管）。",
        ),
        RunnerError::Closed => ApiError::internal("managed runner supervisor is no longer running"),
        RunnerError::Config(message) => ApiError::internal(message),
    }
}

pub(crate) async fn status(
    State(state): State<AppState>,
) -> Result<Json<RunnersStatusPayload>, ApiError> {
    match state.runner_supervisor() {
        Some(supervisor) => {
            let payload = supervisor.status().await.map_err(runner_error)?;
            Ok(Json(payload))
        }
        None => Ok(Json(RunnerSupervisor::disabled_status(
            &state.options().hub_url,
        ))),
    }
}

pub(crate) async fn logs(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<RunnerLogsPayload>, ApiError> {
    let id = parse_runner_id(&raw_id)?;
    match state.runner_supervisor() {
        Some(supervisor) => {
            let payload = supervisor.logs(id).await.map_err(runner_error)?;
            Ok(Json(payload))
        }
        None => Ok(Json(RunnerSupervisor::disabled_logs(id))),
    }
}

pub(crate) async fn restart(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RunnersStatusPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let id = parse_runner_id(&raw_id)?;
    let supervisor = state
        .runner_supervisor()
        .ok_or_else(|| runner_error(RunnerError::Disabled))?;
    supervisor.restart(id).await.map_err(runner_error)?;
    let payload = supervisor.status().await.map_err(runner_error)?;
    Ok(Json(payload))
}

pub(crate) async fn toggle(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RunnersStatusPayload>, ApiError> {
    check_write_gate(state.options(), &headers)?;
    let id = parse_runner_id(&raw_id)?;
    let supervisor = state
        .runner_supervisor()
        .ok_or_else(|| runner_error(RunnerError::Disabled))?;
    supervisor.toggle(id).await.map_err(runner_error)?;
    let payload = supervisor.status().await.map_err(runner_error)?;
    Ok(Json(payload))
}
