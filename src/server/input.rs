use axum::body::Bytes;
use serde::Deserialize;
use serde_json::Value;

use super::ApiError;
use crate::{
    AnomalyKind, HarnessId, HubError, NewHandoff, NewInitiative, NewWorkPackage, ResolutionAction,
    ResolutionActionKind, Seat,
};

pub fn parse_id(raw: &str) -> Result<i64, ApiError> {
    let parsed = raw
        .trim()
        .parse::<i64>()
        .map_err(|_| ApiError::bad_request(format!("invalid numeric id: {raw:?}")))?;
    if parsed <= 0 {
        return Err(ApiError::bad_request(format!(
            "id must be a positive integer: {raw:?}"
        )));
    }
    Ok(parsed)
}

pub fn normalize_token(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace('-', "_")
}

pub(crate) fn parse_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    let bytes: &[u8] = if body.iter().all(u8::is_ascii_whitespace) {
        b"{}"
    } else {
        body
    };
    serde_json::from_slice(bytes)
        .map_err(|error| ApiError::bad_request(format!("invalid JSON request body: {error}")))
}

fn parse_value(body: &Bytes) -> Result<Value, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Err(ApiError::bad_request("request body must not be empty"));
    }
    serde_json::from_slice(body)
        .map_err(|error| ApiError::bad_request(format!("invalid JSON request body: {error}")))
}

#[derive(Debug, Deserialize)]
pub struct CreateInitiativeRequest {
    #[serde(default)]
    pub code: Option<String>,
    pub title: String,
    pub repo_path: String,
    pub base_branch: String,
    #[serde(default)]
    pub integration_branch: Option<String>,
    #[serde(default)]
    pub blueprint_markdown: String,
    #[serde(default)]
    pub max_concurrency: Option<u32>,
    /// Workflow profile selected by id or display name; resolved against
    /// harness preferences and snapshotted onto the new initiative.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Optional explicit allowed delivery-seat list. When a profile is also
    /// selected this overrides the profile's own `delivery_harnesses`.
    #[serde(default)]
    pub delivery_harnesses: Option<Vec<HarnessId>>,
}

impl CreateInitiativeRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn into_model(self) -> NewInitiative {
        NewInitiative {
            code: self.code,
            title: self.title,
            repo_path: self.repo_path,
            base_branch: self.base_branch,
            integration_branch: self.integration_branch,
            blueprint_markdown: self.blueprint_markdown,
            max_concurrency: self.max_concurrency,
            profile_id: None,
            profile_name: None,
            architect_harness: None,
            delivery_harnesses: self.delivery_harnesses,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct WorkPackageInput {
    #[serde(default)]
    pub code: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub non_goals: String,
    #[serde(default)]
    pub verify_cmd: Option<String>,
    #[serde(default)]
    pub is_high_risk: bool,
    #[serde(default, alias = "dependencies")]
    pub depends_on: Vec<String>,
}

impl WorkPackageInput {
    pub fn into_model(self) -> NewWorkPackage {
        NewWorkPackage {
            code: self.code,
            title: self.title,
            description: self.description,
            scope: self.scope,
            non_goals: self.non_goals,
            verify_cmd: self.verify_cmd,
            is_high_risk: self.is_high_risk,
            depends_on: self.depends_on,
        }
    }
}

fn decode_work_packages(value: Value) -> Result<Vec<WorkPackageInput>, ApiError> {
    match value {
        Value::Array(_) => serde_json::from_value(value)
            .map_err(|error| ApiError::bad_request(format!("invalid work package list: {error}"))),
        Value::Object(mut object) => {
            if let Some(list) = object
                .remove("work_packages")
                .or_else(|| object.remove("packages"))
            {
                serde_json::from_value(list).map_err(|error| {
                    ApiError::bad_request(format!("invalid work_packages list: {error}"))
                })
            } else if object.contains_key("title") {
                let input = serde_json::from_value(Value::Object(object)).map_err(|error| {
                    ApiError::bad_request(format!("invalid work package object: {error}"))
                })?;
                Ok(vec![input])
            } else {
                Err(ApiError::bad_request(
                    "expected a work package array, { \"work_packages\": [...] }, or a single work package object",
                ))
            }
        }
        _ => Err(ApiError::bad_request(
            "expected a work package array or object",
        )),
    }
}

pub fn parse_work_packages(body: &Bytes) -> Result<Vec<NewWorkPackage>, ApiError> {
    let value = parse_value(body)?;
    let inputs = decode_work_packages(value)?;
    Ok(inputs
        .into_iter()
        .map(WorkPackageInput::into_model)
        .collect())
}

#[derive(Debug, Deserialize, Default)]
pub struct SubmitRequest {
    #[serde(default)]
    pub summary: String,
}

impl SubmitRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct ReviewRequest {
    #[serde(default, alias = "verdict", alias = "action")]
    pub decision: Option<String>,
    #[serde(default)]
    pub approve: Option<bool>,
    #[serde(default)]
    pub comment: String,
}

impl ReviewRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn approve_flag(&self) -> Result<bool, HubError> {
        let from_text = match self.decision.as_deref().map(normalize_token) {
            None => None,
            Some(token) => match token.as_str() {
                "approve" | "approved" | "pass" | "passed" | "accept" | "accepted" => Some(true),
                "reject" | "rejected" | "fail" | "failed" | "changes_requested" => Some(false),
                other => {
                    return Err(HubError::Validation(format!(
                        "review decision must be approve or reject, got {other:?}"
                    )));
                }
            },
        };
        match (from_text, self.approve) {
            (Some(text), Some(flag)) if text != flag => Err(HubError::Validation(
                "review decision and approve flag disagree".into(),
            )),
            (Some(flag), _) | (None, Some(flag)) => Ok(flag),
            (None, None) => Err(HubError::Validation(
                "review decision is required (approve or reject)".into(),
            )),
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct HandoffRequest {
    #[serde(default)]
    pub source_session_id: String,
    #[serde(default)]
    pub progress_summary: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub key_decisions: String,
    #[serde(default)]
    pub remaining_risks: String,
    #[serde(default)]
    pub next_actions: String,
}

impl HandoffRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn into_model(self) -> NewHandoff {
        NewHandoff {
            source_session_id: self.source_session_id,
            progress_summary: self.progress_summary,
            changed_files: self.changed_files,
            key_decisions: self.key_decisions,
            remaining_risks: self.remaining_risks,
            next_actions: self.next_actions,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct SessionRequest {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub seat: Option<String>,
    #[serde(default)]
    pub token_used: Option<u64>,
    #[serde(default)]
    pub status: Option<String>,
}

pub enum SessionOperation {
    Register {
        harness: String,
        session_id: String,
        seat: Seat,
        token_used: u64,
    },
    UpdateUsage {
        session_id: String,
        token_used: u64,
    },
    Rotate {
        session_id: String,
    },
}

impl SessionRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn operation(&self) -> Result<SessionOperation, HubError> {
        if self.session_id.trim().is_empty() {
            return Err(HubError::Validation("session_id is required".into()));
        }
        let status_token = self.status.as_deref().map(normalize_token);
        let explicit_action = self.action.as_deref().map(normalize_token);
        let action = match explicit_action.as_deref() {
            Some("register" | "create" | "register_session" | "session_registered") => "register",
            Some("update" | "usage" | "update_usage" | "update_token_used") => "update",
            Some("rotate" | "archive" | "session_rotated") => "rotate",
            Some(other) => {
                return Err(HubError::Validation(format!(
                    "unknown session action: {other:?}"
                )));
            }
            None => {
                if status_token.as_deref() == Some("rotated") {
                    "rotate"
                } else if self.harness.is_some() {
                    "register"
                } else if self.token_used.is_some() {
                    "update"
                } else if self.status.is_some() {
                    return Err(HubError::Validation(
                        "sessions may only transition to ROTATED through this endpoint".into(),
                    ));
                } else {
                    return Err(HubError::Validation(
                        "cannot infer session action; pass action=register, update_usage, or rotate"
                            .into(),
                    ));
                }
            }
        };
        match action {
            "register" => {
                if let Some(token) = status_token.as_deref()
                    && token != "active"
                {
                    return Err(HubError::Validation(
                        "newly registered sessions must have ACTIVE status".into(),
                    ));
                }
                let harness = self
                    .harness
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        HubError::Validation("harness is required to register a session".into())
                    })?;
                let seat = parse_seat(self.seat.as_deref().ok_or_else(|| {
                    HubError::Validation("seat is required to register a session".into())
                })?)?;
                Ok(SessionOperation::Register {
                    harness: harness.to_owned(),
                    session_id: self.session_id.clone(),
                    seat,
                    token_used: self.token_used.unwrap_or(0),
                })
            }
            "update" => {
                if status_token.is_some() {
                    return Err(HubError::Validation(
                        "status cannot be changed by a usage update".into(),
                    ));
                }
                let token_used = self.token_used.ok_or_else(|| {
                    HubError::Validation("token_used is required for a usage update".into())
                })?;
                Ok(SessionOperation::UpdateUsage {
                    session_id: self.session_id.clone(),
                    token_used,
                })
            }
            _ => {
                if let Some(token) = status_token.as_deref()
                    && token != "rotated"
                {
                    return Err(HubError::Validation(
                        "rotate requires status ROTATED".into(),
                    ));
                }
                Ok(SessionOperation::Rotate {
                    session_id: self.session_id.clone(),
                })
            }
        }
    }
}

pub fn parse_seat(raw: &str) -> Result<Seat, HubError> {
    match normalize_token(raw).as_str() {
        "architect" => Ok(Seat::Architect),
        "lead" => Ok(Seat::Lead),
        other => Err(HubError::Validation(format!(
            "seat must be architect or lead, got {other:?}"
        ))),
    }
}

fn parse_anomaly(raw: Option<&str>) -> Result<AnomalyKind, HubError> {
    match raw.map(normalize_token).as_deref().unwrap_or("error") {
        "error" => Ok(AnomalyKind::Error),
        "blocked" => Ok(AnomalyKind::Blocked),
        "timeout" => Ok(AnomalyKind::Timeout),
        other => Err(HubError::Validation(format!(
            "anomaly must be error, blocked, or timeout, got {other:?}"
        ))),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct EscalateRequest {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub architect_advice: Option<String>,
    #[serde(default)]
    pub seat: Option<String>,
    #[serde(default)]
    pub anomaly: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

pub enum Escalation {
    Blueprint {
        seat: Seat,
        background: String,
        options: Vec<String>,
        architect_advice: String,
    },
    ExecutionAnomaly {
        anomaly: AnomalyKind,
        detail: String,
    },
    HighRisk {
        reason: String,
    },
}

impl EscalateRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn escalation(&self) -> Result<Escalation, HubError> {
        let kind = match self.kind.as_deref().map(normalize_token) {
            None => "blueprint_boundary".to_owned(),
            Some(value) => value,
        };
        match kind.as_str() {
            "blueprint" | "blueprint_boundary" | "blueprint_gap" => Ok(Escalation::Blueprint {
                seat: match self.seat.as_deref() {
                    Some(value) => parse_seat(value)?,
                    None => Seat::Architect,
                },
                background: self.background.clone().unwrap_or_default(),
                options: self.options.clone(),
                architect_advice: self.architect_advice.clone().unwrap_or_default(),
            }),
            "anomaly" | "execution_anomaly" => Ok(Escalation::ExecutionAnomaly {
                anomaly: parse_anomaly(self.anomaly.as_deref())?,
                detail: self
                    .detail
                    .clone()
                    .or_else(|| self.background.clone())
                    .unwrap_or_default(),
            }),
            "high_risk" | "risk" => Ok(Escalation::HighRisk {
                reason: self
                    .reason
                    .clone()
                    .or_else(|| self.background.clone())
                    .unwrap_or_default(),
            }),
            other => Err(HubError::Validation(format!(
                "unsupported decision kind for escalate: {other:?}"
            ))),
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct ResolveDecisionRequest {
    #[serde(default, alias = "type")]
    pub action: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub blueprint_markdown: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
}

impl ResolveDecisionRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }

    pub fn resolution_action(&self) -> Result<ResolutionAction, HubError> {
        let action_raw = self
            .action
            .as_deref()
            .ok_or_else(|| HubError::Validation("resolution action is required".into()))?;
        let token = normalize_token(action_raw).to_ascii_uppercase();
        let kind = ResolutionActionKind::parse(&token).map_err(|_| {
            HubError::Validation(format!("unknown resolution action: {action_raw:?}"))
        })?;
        match kind {
            ResolutionActionKind::AcceptAdvice => Ok(ResolutionAction::AcceptAdvice),
            ResolutionActionKind::Directive => Ok(ResolutionAction::Directive),
            ResolutionActionKind::ResetRetriesAndContinue => {
                Ok(ResolutionAction::ResetRetriesAndContinue)
            }
            ResolutionActionKind::UpdateBlueprint => {
                let blueprint_markdown = self
                    .blueprint_markdown
                    .clone()
                    .or_else(|| match self.payload.as_ref() {
                        Some(Value::String(value)) => Some(value.clone()),
                        Some(Value::Object(object)) => object
                            .get("blueprint_markdown")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        _ => None,
                    })
                    .unwrap_or_default();
                Ok(ResolutionAction::UpdateBlueprint { blueprint_markdown })
            }
            ResolutionActionKind::ApproveHighRisk => Ok(ResolutionAction::ApproveHighRisk),
            ResolutionActionKind::CancelWorkPackage => Ok(ResolutionAction::CancelWorkPackage),
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UpdateBlueprintRequest {
    /// Defaults to the architect seat when omitted.
    #[serde(default)]
    pub seat: Option<String>,
    #[serde(default)]
    pub blueprint_markdown: String,
}

impl UpdateBlueprintRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct PatchInitiativeRequest {
    #[serde(default)]
    pub max_concurrency: Option<u32>,
    /// Workflow profile selected by id or display name; re-snapshots
    /// `profile_id` / `profile_name` / `architect_harness` / `delivery_harnesses`.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Explicit replacement allowed delivery-seat list (non-empty after
    /// deduplication). Can be combined with `profile_id` or set alone.
    #[serde(default)]
    pub delivery_harnesses: Option<Vec<HarnessId>>,
}

impl PatchInitiativeRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct DshSessionsCleanupRequest {
    pub action: String,
}

impl DshSessionsCleanupRequest {
    pub fn parse(body: &Bytes) -> Result<Self, ApiError> {
        parse_body(body)
    }
}
