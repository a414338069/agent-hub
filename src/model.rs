use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::HubError;
use crate::harness::HarnessId;

pub type Timestamp = i64;

/// Request header used by the MCP proxy to identify itself. The owner-only
/// decision resolution route hard-rejects this marker.
pub const CLIENT_KIND_HEADER: &str = "x-agent-hub-client";
/// Client marker sent by the stdio MCP proxy (the architect seat).
pub const MCP_ARCHITECT_CLIENT: &str = "mcp-architect";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainMergeStatus {
    Merged,
    Pending,
    Unknown,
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

/// Which seat owns an open decision. `HUMAN` decisions can only be resolved by
/// the owner route; `ARCHITECT` decisions may be handled in place by the
/// architect within the per-package intervention budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OwnerTier {
    Architect,
    Human,
}

impl OwnerTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Architect => "ARCHITECT",
            Self::Human => "HUMAN",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "ARCHITECT" => Ok(Self::Architect),
            "HUMAN" => Ok(Self::Human),
            other => Err(HubError::CorruptData(format!(
                "unknown owner tier: {other}"
            ))),
        }
    }
}

/// Why a decision was opened. Persisted as a stable snake_case token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionTriggerSource {
    GateFailure,
    ReviewRejection,
    MergeConflict,
    ExecutionAnomalyError,
    ExecutionAnomalyBlocked,
    ExecutionAnomalyTimeout,
    BlueprintBoundary,
    HighRisk,
}

impl DecisionTriggerSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GateFailure => "gate_failure",
            Self::ReviewRejection => "review_rejection",
            Self::MergeConflict => "merge_conflict",
            Self::ExecutionAnomalyError => "execution_anomaly_error",
            Self::ExecutionAnomalyBlocked => "execution_anomaly_blocked",
            Self::ExecutionAnomalyTimeout => "execution_anomaly_timeout",
            Self::BlueprintBoundary => "blueprint_boundary",
            Self::HighRisk => "high_risk",
        }
    }

    pub fn parse(value: &str) -> Result<Self, HubError> {
        match value {
            "gate_failure" => Ok(Self::GateFailure),
            "review_rejection" => Ok(Self::ReviewRejection),
            "merge_conflict" => Ok(Self::MergeConflict),
            "execution_anomaly_error" => Ok(Self::ExecutionAnomalyError),
            "execution_anomaly_blocked" => Ok(Self::ExecutionAnomalyBlocked),
            "execution_anomaly_timeout" => Ok(Self::ExecutionAnomalyTimeout),
            "blueprint_boundary" => Ok(Self::BlueprintBoundary),
            "high_risk" => Ok(Self::HighRisk),
            other => Err(HubError::CorruptData(format!(
                "unknown decision trigger source: {other}"
            ))),
        }
    }

    /// Pure technical/environment failures that the architect seat may handle
    /// directly while it still has intervention budget.
    pub const fn is_architect_routable(self) -> bool {
        matches!(
            self,
            Self::GateFailure
                | Self::MergeConflict
                | Self::ExecutionAnomalyError
                | Self::ExecutionAnomalyTimeout
        )
    }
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
    DecisionEscalatedToHuman,
    SessionRegistered,
    SessionRotated,
    WorkPackagePaused,
    WorkPackageResumed,
    InitiativePaused,
    InitiativeResumed,
    InitiativeCompleted,
    InitiativeCancelled,
    InitiativeConcurrencyUpdated,
    InitiativeRoutingUpdated,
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
            Self::DecisionEscalatedToHuman => "decision_escalated_to_human",
            Self::SessionRegistered => "session_registered",
            Self::SessionRotated => "session_rotated",
            Self::WorkPackagePaused => "work_package_paused",
            Self::WorkPackageResumed => "work_package_resumed",
            Self::InitiativePaused => "initiative_paused",
            Self::InitiativeResumed => "initiative_resumed",
            Self::InitiativeCompleted => "initiative_completed",
            Self::InitiativeCancelled => "initiative_cancelled",
            Self::InitiativeConcurrencyUpdated => "initiative_concurrency_updated",
            Self::InitiativeRoutingUpdated => "initiative_routing_updated",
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
            "decision_escalated_to_human" => Ok(Self::DecisionEscalatedToHuman),
            "session_registered" => Ok(Self::SessionRegistered),
            "session_rotated" => Ok(Self::SessionRotated),
            "work_package_paused" => Ok(Self::WorkPackagePaused),
            "work_package_resumed" => Ok(Self::WorkPackageResumed),
            "initiative_paused" => Ok(Self::InitiativePaused),
            "initiative_resumed" => Ok(Self::InitiativeResumed),
            "initiative_completed" => Ok(Self::InitiativeCompleted),
            "initiative_cancelled" => Ok(Self::InitiativeCancelled),
            "initiative_concurrency_updated" => Ok(Self::InitiativeConcurrencyUpdated),
            "initiative_routing_updated" => Ok(Self::InitiativeRoutingUpdated),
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
    OwnerTier,
    DecisionTriggerSource,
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
    OwnerTier,
    DecisionTriggerSource,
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
    /// Workflow-profile identifier snapshotted when the initiative was created
    /// or switched. `None` for legacy initiatives created before v0.7.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Display name of the snapshotted workflow profile.
    #[serde(default)]
    pub profile_name: Option<String>,
    /// Reviewer-seat harness of the snapshotted workflow profile.
    #[serde(default)]
    pub architect_harness: Option<HarnessId>,
    /// Hard allow-list of delivery-seat harnesses for `claim`. `None` keeps the
    /// legacy unrestricted routing; `Some` rejects anonymous or other seats.
    #[serde(default)]
    pub delivery_harnesses: Option<Vec<HarnessId>>,
    /// Live Git probe result for `COMPLETED` initiatives (`merged`, `pending`,
    /// or `unknown`). Populated at HTTP read time; `None` for non-completed
    /// initiatives or direct storage reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_merge_status: Option<MainMergeStatus>,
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
    /// Resolved workflow-profile snapshot to bind at creation time. The server
    /// resolves the requested `profile_id` (by id or name) against harness
    /// preferences before calling the Hub.
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub profile_name: Option<String>,
    #[serde(default)]
    pub architect_harness: Option<HarnessId>,
    /// Explicit allowed delivery-seat harnesses; `None` leaves the initiative
    /// unrestricted unless a bound profile supplies its snapshot list.
    #[serde(default)]
    pub delivery_harnesses: Option<Vec<HarnessId>>,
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
            profile_id: None,
            profile_name: None,
            architect_harness: None,
            delivery_harnesses: None,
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
    /// How many times the architect seat has resolved a technical decision for
    /// this package. Reset to zero by an owner reset/blueprint update.
    pub architect_interventions: u32,
    /// Harness that originally claimed the package (`dsh_desktop`, `pi_agent`,
    /// ...); `None` for packages claimed without an attribution or before v6.
    #[serde(default)]
    pub claimed_harness: Option<String>,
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
    /// Which seat is allowed to resolve this decision.
    pub owner_tier: OwnerTier,
    /// Why the decision was opened; `None` only for historical rows.
    pub trigger_source: Option<DecisionTriggerSource>,
    /// Which actor ultimately resolved the decision (`owner` / `architect`).
    pub resolved_by: Option<Actor>,
    /// Set when an ARCHITECT-tier decision was escalated (in place or at
    /// creation because the intervention budget was exhausted).
    pub escalated_from_tier: Option<OwnerTier>,
    pub escalated_at: Option<Timestamp>,
    /// Human-friendly view of the decision: `{ summary, impact, why_human, option_effects? }`.
    pub human_brief: Option<Value>,
    /// Raw error/log evidence, folded by default in the UI.
    pub raw_evidence: Option<String>,
    pub created_at: Timestamp,
    pub resolved_at: Option<Timestamp>,
}

/// Human-facing explanation supplied when the architect escalates a technical
/// decision to the owner.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HumanEscalationInput {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub impact: Option<String>,
    #[serde(default)]
    pub why_human: Option<String>,
    #[serde(default)]
    pub option_effects: Option<Value>,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    #[serde(default)]
    pub architect_advice: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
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
    pub open_human: u32,
    pub open_architect: u32,
}

/// Exact four-bucket token totals plus context waterline for one aggregation
/// scope (initiative, work package, seat or model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UsageSummary {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Sum of the four buckets above.
    pub total_tokens: u64,
    /// `cache_read_tokens / (input_tokens + cache_read_tokens + cache_write_tokens)`.
    pub cache_hit_rate: f64,
    /// Highest observed context waterline in this scope (not a sum).
    pub context_peak_tokens: u64,
    pub turns_count: u64,
    /// Number of ledger rows aggregated into this summary.
    pub entries: u32,
}

impl UsageSummary {
    pub(crate) fn from_rows<'a>(
        rows: impl IntoIterator<Item = &'a UsageLedgerEntry>,
    ) -> Self {
        let mut summary = Self::default();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            summary.input_tokens = summary.input_tokens.saturating_add(row.input_tokens);
            summary.output_tokens = summary.output_tokens.saturating_add(row.output_tokens);
            summary.cache_read_tokens = summary
                .cache_read_tokens
                .saturating_add(row.cache_read_tokens);
            summary.cache_write_tokens = summary
                .cache_write_tokens
                .saturating_add(row.cache_write_tokens);
            summary.context_peak_tokens = summary
                .context_peak_tokens
                .max(row.context_peak_tokens);
            summary.turns_count = summary.turns_count.saturating_add(row.turns_count);
            seen.insert(row.id);
        }
        summary.entries = u32::try_from(seen.len()).unwrap_or(u32::MAX);
        summary.total_tokens = summary
            .input_tokens
            .saturating_add(summary.output_tokens)
            .saturating_add(summary.cache_read_tokens)
            .saturating_add(summary.cache_write_tokens);
        let prompt_tokens = summary
            .input_tokens
            .saturating_add(summary.cache_read_tokens)
            .saturating_add(summary.cache_write_tokens);
        summary.cache_hit_rate = if prompt_tokens == 0 {
            0.0
        } else {
            summary.cache_read_tokens as f64 / prompt_tokens as f64
        };
        summary
    }
}

/// One row of the idempotent token usage ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLedgerEntry {
    pub id: i64,
    pub initiative_id: i64,
    pub work_package_id: Option<i64>,
    pub seat: Seat,
    pub session_id: String,
    /// Optional harness attribution; reports may omit it (`NULL` in storage).
    #[serde(default)]
    pub harness: Option<String>,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub context_peak_tokens: u64,
    pub turns_count: u64,
    pub source: String,
    pub updated_at: Timestamp,
}

fn default_usage_source() -> String {
    "exact_events".to_owned()
}

/// Payload of `POST /api/usage/report`. Upserted by
/// `(initiative_id, work_package_id, seat, session_id, model)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageReport {
    pub initiative_id: i64,
    #[serde(default)]
    pub work_package_id: Option<i64>,
    pub seat: Seat,
    pub session_id: String,
    /// Optional harness attribution; missing, `null` or blank is stored as NULL.
    #[serde(default)]
    pub harness: Option<String>,
    pub model: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub context_peak_tokens: u64,
    #[serde(default)]
    pub turns_count: u64,
    #[serde(default = "default_usage_source")]
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageByWorkPackage {
    pub work_package_id: i64,
    pub work_package_code: String,
    pub work_package_title: String,
    pub total: UsageSummary,
    pub lead: UsageSummary,
    pub architect: UsageSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitiativeUsage {
    pub initiative_id: i64,
    pub total: UsageSummary,
    /// Always carries both `architect` and `lead` keys.
    pub by_seat: BTreeMap<String, UsageSummary>,
    pub by_model: BTreeMap<String, UsageSummary>,
    /// Grouped by harness attribution; rows without one are grouped under
    /// `"unknown"`.
    pub by_harness: BTreeMap<String, UsageSummary>,
    pub by_work_package: Vec<UsageByWorkPackage>,
    /// Rows with `work_package_id IS NULL`.
    pub initiative_overhead: UsageSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SyncArchitectRequest {
    pub initiative_id: i64,
    #[serde(default)]
    pub conversation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncArchitectResult {
    /// `false` when no readable transcript could be found; no numbers are
    /// fabricated in that case.
    pub collected: bool,
    pub initiative_id: i64,
    pub conversations_scanned: u32,
    pub matched_conversations: Vec<String>,
    pub entries_written: u32,
    pub total: UsageSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
