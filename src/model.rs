use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::HubError;

pub type Timestamp = i64;

pub(crate) fn now_millis() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seat {
    Architect,
    Lead,
}

impl Seat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Architect => "architect",
            Self::Lead => "lead",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "architect" => Ok(Self::Architect),
            "lead" => Ok(Self::Lead),
            other => Err(HubError::CorruptData(format!("unknown seat: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    Owner,
    Architect,
    Lead,
    System,
}

impl Actor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Architect => "architect",
            Self::Lead => "lead",
            Self::System => "system",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "owner" => Ok(Self::Owner),
            "architect" => Ok(Self::Architect),
            "lead" => Ok(Self::Lead),
            "system" => Ok(Self::System),
            other => Err(HubError::CorruptData(format!("unknown actor: {other}"))),
        }
    }
}

impl From<Seat> for Actor {
    fn from(seat: Seat) -> Self {
        match seat {
            Seat::Architect => Self::Architect,
            Seat::Lead => Self::Lead,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InitiativeStatus {
    Active,
    Paused,
    Completed,
    Cancelled,
}

impl InitiativeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Paused => "PAUSED",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "ACTIVE" => Ok(Self::Active),
            "PAUSED" => Ok(Self::Paused),
            "COMPLETED" => Ok(Self::Completed),
            "CANCELLED" => Ok(Self::Cancelled),
            other => Err(HubError::CorruptData(format!(
                "unknown initiative status: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkPackageStatus {
    Draft,
    BlockedByDep,
    ReadyForDev,
    InDev,
    GateChecking,
    InReview,
    Merging,
    Done,
    BlockedOnHuman,
    Paused,
    Cancelled,
}

impl WorkPackageStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "DRAFT",
            Self::BlockedByDep => "BLOCKED_BY_DEP",
            Self::ReadyForDev => "READY_FOR_DEV",
            Self::InDev => "IN_DEV",
            Self::GateChecking => "GATE_CHECKING",
            Self::InReview => "IN_REVIEW",
            Self::Merging => "MERGING",
            Self::Done => "DONE",
            Self::BlockedOnHuman => "BLOCKED_ON_HUMAN",
            Self::Paused => "PAUSED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "DRAFT" => Ok(Self::Draft),
            "BLOCKED_BY_DEP" => Ok(Self::BlockedByDep),
            "READY_FOR_DEV" => Ok(Self::ReadyForDev),
            "IN_DEV" => Ok(Self::InDev),
            "GATE_CHECKING" => Ok(Self::GateChecking),
            "IN_REVIEW" => Ok(Self::InReview),
            "MERGING" => Ok(Self::Merging),
            "DONE" => Ok(Self::Done),
            "BLOCKED_ON_HUMAN" => Ok(Self::BlockedOnHuman),
            "PAUSED" => Ok(Self::Paused),
            "CANCELLED" => Ok(Self::Cancelled),
            other => Err(HubError::CorruptData(format!(
                "unknown work package status: {other}"
            ))),
        }
    }

    /// States that own a delivery slot. Paused / blocked packages preserve a
    /// slot through `paused_from` / `blocked_from`; see the hub helpers.
    pub const fn is_active_delivery(self) -> bool {
        matches!(
            self,
            Self::InDev | Self::GateChecking | Self::InReview | Self::Merging
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionStatus {
    Active,
    Rotated,
    Failed,
    Cancelled,
}

impl SessionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "ACTIVE",
            Self::Rotated => "ROTATED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "ACTIVE" => Ok(Self::Active),
            "ROTATED" => Ok(Self::Rotated),
            "FAILED" => Ok(Self::Failed),
            "CANCELLED" => Ok(Self::Cancelled),
            other => Err(HubError::CorruptData(format!(
                "unknown session status: {other}"
            ))),
        }
    }
}

/// The five human-intervention redlines from SPEC §7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DecisionKind {
    ReworkBreaker,
    BlueprintBoundary,
    MergeConflict,
    ExecutionAnomaly,
    HighRisk,
}

impl DecisionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReworkBreaker => "REWORK_BREAKER",
            Self::BlueprintBoundary => "BLUEPRINT_BOUNDARY",
            Self::MergeConflict => "MERGE_CONFLICT",
            Self::ExecutionAnomaly => "EXECUTION_ANOMALY",
            Self::HighRisk => "HIGH_RISK",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "REWORK_BREAKER" => Ok(Self::ReworkBreaker),
            "BLUEPRINT_BOUNDARY" => Ok(Self::BlueprintBoundary),
            "MERGE_CONFLICT" => Ok(Self::MergeConflict),
            "EXECUTION_ANOMALY" => Ok(Self::ExecutionAnomaly),
            "HIGH_RISK" => Ok(Self::HighRisk),
            other => Err(HubError::CorruptData(format!(
                "unknown decision kind: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DecisionStatus {
    Open,
    Resolved,
}

impl DecisionStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Resolved => "RESOLVED",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "OPEN" => Ok(Self::Open),
            "RESOLVED" => Ok(Self::Resolved),
            other => Err(HubError::CorruptData(format!(
                "unknown decision status: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResolutionActionKind {
    AcceptAdvice,
    Directive,
    ResetRetriesAndContinue,
    UpdateBlueprint,
    ApproveHighRisk,
    CancelWorkPackage,
}

impl ResolutionActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptAdvice => "ACCEPT_ADVICE",
            Self::Directive => "DIRECTIVE",
            Self::ResetRetriesAndContinue => "RESET_RETRIES_AND_CONTINUE",
            Self::UpdateBlueprint => "UPDATE_BLUEPRINT",
            Self::ApproveHighRisk => "APPROVE_HIGH_RISK",
            Self::CancelWorkPackage => "CANCEL_WORK_PACKAGE",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "ACCEPT_ADVICE" => Ok(Self::AcceptAdvice),
            "DIRECTIVE" => Ok(Self::Directive),
            "RESET_RETRIES_AND_CONTINUE" => Ok(Self::ResetRetriesAndContinue),
            "UPDATE_BLUEPRINT" => Ok(Self::UpdateBlueprint),
            "APPROVE_HIGH_RISK" => Ok(Self::ApproveHighRisk),
            "CANCEL_WORK_PACKAGE" => Ok(Self::CancelWorkPackage),
            other => Err(HubError::CorruptData(format!(
                "unknown resolution action: {other}"
            ))),
        }
    }
}

/// Owner resolution action, including the payload required by blueprint updates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum ResolutionAction {
    AcceptAdvice,
    Directive,
    ResetRetriesAndContinue,
    UpdateBlueprint { blueprint_markdown: String },
    ApproveHighRisk,
    CancelWorkPackage,
}

impl ResolutionAction {
    pub fn kind(&self) -> ResolutionActionKind {
        match self {
            Self::AcceptAdvice => ResolutionActionKind::AcceptAdvice,
            Self::Directive => ResolutionActionKind::Directive,
            Self::ResetRetriesAndContinue => ResolutionActionKind::ResetRetriesAndContinue,
            Self::UpdateBlueprint { .. } => ResolutionActionKind::UpdateBlueprint,
            Self::ApproveHighRisk => ResolutionActionKind::ApproveHighRisk,
            Self::CancelWorkPackage => ResolutionActionKind::CancelWorkPackage,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    Error,
    Blocked,
    Timeout,
}

impl AnomalyKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Blocked => "blocked",
            Self::Timeout => "timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineEventType {
    InitiativeCreated,
    BlueprintUpdated,
    BlueprintLocked,
    WorkPackageCreated,
    WorkPackageStateChanged,
    WorkPackageClaimed,
    SubmissionReceived,
    GateFailed,
    GatePassed,
    ReviewRejected,
    ReviewApproved,
    MergeConflict,
    MergeSucceeded,
    CleanupDeferred,
    HandoffSaved,
    DecisionCreated,
    DecisionResolved,
    SessionRegistered,
    SessionRotated,
    WorkPackagePaused,
    WorkPackageResumed,
    InitiativePaused,
    InitiativeResumed,
    InitiativeCompleted,
    InitiativeCancelled,
}

impl TimelineEventType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InitiativeCreated => "initiative_created",
            Self::BlueprintUpdated => "blueprint_updated",
            Self::BlueprintLocked => "blueprint_locked",
            Self::WorkPackageCreated => "work_package_created",
            Self::WorkPackageStateChanged => "work_package_state_changed",
            Self::WorkPackageClaimed => "work_package_claimed",
            Self::SubmissionReceived => "submission_received",
            Self::GateFailed => "gate_failed",
            Self::GatePassed => "gate_passed",
            Self::ReviewRejected => "review_rejected",
            Self::ReviewApproved => "review_approved",
            Self::MergeConflict => "merge_conflict",
            Self::MergeSucceeded => "merge_succeeded",
            Self::CleanupDeferred => "cleanup_deferred",
            Self::HandoffSaved => "handoff_saved",
            Self::DecisionCreated => "decision_created",
            Self::DecisionResolved => "decision_resolved",
            Self::SessionRegistered => "session_registered",
            Self::SessionRotated => "session_rotated",
            Self::WorkPackagePaused => "work_package_paused",
            Self::WorkPackageResumed => "work_package_resumed",
            Self::InitiativePaused => "initiative_paused",
            Self::InitiativeResumed => "initiative_resumed",
            Self::InitiativeCompleted => "initiative_completed",
            Self::InitiativeCancelled => "initiative_cancelled",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "initiative_created" => Ok(Self::InitiativeCreated),
            "blueprint_updated" => Ok(Self::BlueprintUpdated),
            "blueprint_locked" => Ok(Self::BlueprintLocked),
            "work_package_created" => Ok(Self::WorkPackageCreated),
            "work_package_state_changed" => Ok(Self::WorkPackageStateChanged),
            "work_package_claimed" => Ok(Self::WorkPackageClaimed),
            "submission_received" => Ok(Self::SubmissionReceived),
            "gate_failed" => Ok(Self::GateFailed),
            "gate_passed" => Ok(Self::GatePassed),
            "review_rejected" => Ok(Self::ReviewRejected),
            "review_approved" => Ok(Self::ReviewApproved),
            "merge_conflict" => Ok(Self::MergeConflict),
            "merge_succeeded" => Ok(Self::MergeSucceeded),
            "cleanup_deferred" => Ok(Self::CleanupDeferred),
            "handoff_saved" => Ok(Self::HandoffSaved),
            "decision_created" => Ok(Self::DecisionCreated),
            "decision_resolved" => Ok(Self::DecisionResolved),
            "session_registered" => Ok(Self::SessionRegistered),
            "session_rotated" => Ok(Self::SessionRotated),
            "work_package_paused" => Ok(Self::WorkPackagePaused),
            "work_package_resumed" => Ok(Self::WorkPackageResumed),
            "initiative_paused" => Ok(Self::InitiativePaused),
            "initiative_resumed" => Ok(Self::InitiativeResumed),
            "initiative_completed" => Ok(Self::InitiativeCompleted),
            "initiative_cancelled" => Ok(Self::InitiativeCancelled),
            other => Err(HubError::CorruptData(format!(
                "unknown timeline event type: {other}"
            ))),
        }
    }
}

macro_rules! impl_sql_from_text {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl rusqlite::types::FromSql for $ty {
                fn column_result(
                    value: rusqlite::types::ValueRef<'_>,
                ) -> rusqlite::types::FromSqlResult<Self> {
                    let text = value.as_str()?;
                    <$ty>::parse(text).map_err(|_| rusqlite::types::FromSqlError::InvalidType)
                }
            }
        )+
    };
}

impl_sql_from_text!(
    Seat,
    Actor,
    InitiativeStatus,
    WorkPackageStatus,
    SessionStatus,
    DecisionKind,
    DecisionStatus,
    ResolutionActionKind,
    TimelineEventType,
);

macro_rules! impl_display_from_as_str {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl fmt::Display for $ty {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(self.as_str())
                }
            }
        )+
    };
}

impl_display_from_as_str!(
    Seat,
    Actor,
    InitiativeStatus,
    WorkPackageStatus,
    SessionStatus,
    DecisionKind,
    DecisionStatus,
    ResolutionActionKind,
    TimelineEventType,
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Initiative {
    pub id: i64,
    pub code: String,
    pub title: String,
    pub repo_path: String,
    pub base_branch: String,
    pub integration_branch: String,
    pub blueprint_markdown: String,
    pub blueprint_version: u32,
    pub blueprint_locked: bool,
    pub status: InitiativeStatus,
    pub max_concurrency: u32,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewInitiative {
    /// Optional explicit code; otherwise auto-allocated as `REQ-001`, `REQ-002`, ...
    pub code: Option<String>,
    pub title: String,
    pub repo_path: String,
    pub base_branch: String,
    /// Defaults to `hub/<code>`.
    pub integration_branch: Option<String>,
    pub blueprint_markdown: String,
    /// Defaults to [`crate::HubConfig::max_concurrency`].
    pub max_concurrency: Option<u32>,
}

impl NewInitiative {
    pub fn new(
        title: impl Into<String>,
        repo_path: impl Into<String>,
        base_branch: impl Into<String>,
        blueprint_markdown: impl Into<String>,
    ) -> Self {
        Self {
            code: None,
            title: title.into(),
            repo_path: repo_path.into(),
            base_branch: base_branch.into(),
            integration_branch: None,
            blueprint_markdown: blueprint_markdown.into(),
            max_concurrency: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPackage {
    pub id: i64,
    pub code: String,
    pub initiative_id: i64,
    pub title: String,
    pub description: String,
    pub scope: String,
    pub non_goals: String,
    pub verify_cmd: Option<String>,
    pub is_high_risk: bool,
    pub high_risk_released: bool,
    pub status: WorkPackageStatus,
    pub paused_from: Option<WorkPackageStatus>,
    pub blocked_from: Option<WorkPackageStatus>,
    /// Current (or most recently entered) **推进轮**.
    pub review_round: u32,
    /// Consecutive mechanical gate failures; reset by a passing gate.
    pub gate_failures: u32,
    /// Merge-conflict retry attempts; reset only by an owner resolution.
    pub conflict_retries: u32,
    pub worktree_path: Option<String>,
    pub branch_name: Option<String>,
    pub last_heartbeat_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Dependency work package codes, ordered by code.
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWorkPackage {
    /// Optional explicit code; otherwise auto-allocated as `WP-001`, `WP-002`, ...
    pub code: Option<String>,
    pub title: String,
    pub description: String,
    pub scope: String,
    pub non_goals: String,
    pub verify_cmd: Option<String>,
    pub is_high_risk: bool,
    /// Dependency work package codes, either in this batch or already in the initiative.
    pub depends_on: Vec<String>,
}

impl NewWorkPackage {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            code: None,
            title: title.into(),
            description: String::new(),
            scope: String::new(),
            non_goals: String::new(),
            verify_cmd: None,
            is_high_risk: false,
            depends_on: Vec::new(),
        }
    }

    pub fn coded(code: impl Into<String>, title: impl Into<String>) -> Self {
        let mut package = Self::new(title);
        package.code = Some(code.into());
        package
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: i64,
    pub code: String,
    pub work_package_id: i64,
    pub kind: DecisionKind,
    pub background: String,
    pub options: Vec<String>,
    pub architect_advice: String,
    pub status: DecisionStatus,
    /// Backend-owned recommendation derived from the architect's advice.
    /// Optional because historical rows (schema v2) migrate with NULL.
    pub recommended_action: Option<ResolutionActionKind>,
    pub resolution_action: Option<ResolutionActionKind>,
    pub resolution_comment: Option<String>,
    pub created_at: Timestamp,
    pub resolved_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub work_package_id: i64,
    pub seq: u32,
    pub harness: String,
    pub session_id: String,
    pub seat: Seat,
    pub status: SessionStatus,
    pub token_used: u64,
    pub rounds_in_session: u32,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewHandoff {
    pub source_session_id: String,
    pub progress_summary: String,
    pub changed_files: Vec<String>,
    pub key_decisions: String,
    pub remaining_risks: String,
    pub next_actions: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    pub id: i64,
    pub work_package_id: i64,
    pub source_session_id: String,
    pub version: u32,
    pub progress_summary: String,
    pub changed_files: Vec<String>,
    pub key_decisions: String,
    pub remaining_risks: String,
    pub next_actions: String,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEvent {
    /// Autoincrement sequence, also usable as the future SSE event id.
    pub id: i64,
    pub initiative_id: i64,
    pub work_package_id: Option<i64>,
    pub event_type: TimelineEventType,
    pub actor: Actor,
    pub session_id: Option<String>,
    pub payload: Value,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageInfo {
    pub journal_mode: String,
    pub foreign_keys: bool,
    pub schema_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InitiativeCounts {
    pub total: u32,
    pub active: u32,
    pub paused: u32,
    pub completed: u32,
    pub cancelled: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkPackageCounts {
    pub total: u32,
    pub by_status: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DecisionCounts {
    pub open: u32,
    pub resolved: u32,
}

/// Global snapshot used by status clients and by the race-safe `wait` CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSummary {
    pub globally_paused: bool,
    pub initiatives: InitiativeCounts,
    pub work_packages: WorkPackageCounts,
    pub decisions: DecisionCounts,
    pub latest_event_id: Option<i64>,
    pub storage: StorageInfo,
}
