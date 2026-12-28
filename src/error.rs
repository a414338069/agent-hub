use thiserror::Error;

use crate::model::{DecisionKind, ResolutionActionKind, SessionStatus, WorkPackageStatus};

/// Errors observable at the public domain boundary.
#[derive(Debug, Error)]
pub enum HubError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("invalid input: {0}")]
    Validation(String),
    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },
    #[error("work package {work_package_id} cannot transition from {from} to {to}")]
    InvalidTransition {
        work_package_id: i64,
        from: WorkPackageStatus,
        to: WorkPackageStatus,
    },
    #[error("work package {work_package_id} is paused")]
    WorkPackagePaused { work_package_id: i64 },
    #[error("initiative {initiative_id} is paused")]
    InitiativePaused { initiative_id: i64 },
    #[error("global pause is active; resume before creating a new initiative")]
    GloballyPaused,
    #[error("initiative {initiative_id} is not active")]
    InitiativeNotActive { initiative_id: i64 },
    #[error("initiative {initiative_id} blueprint is locked")]
    BlueprintLocked { initiative_id: i64 },
    #[error("initiative {initiative_id} blueprint is already locked")]
    BlueprintAlreadyLocked { initiative_id: i64 },
    #[error("action forbidden: {0}")]
    Forbidden(String),
    #[error("dependency cycle detected among work packages: {}", .codes.join(", "))]
    DagCycle { codes: Vec<String> },
    #[error(
        "work package {package_code} cannot depend on {dependency_code} from another initiative"
    )]
    CrossInitiativeDependency {
        package_code: String,
        dependency_code: String,
    },
    #[error("work package {package_code} references unknown dependency {dependency_code}")]
    UnknownDependency {
        package_code: String,
        dependency_code: String,
    },
    #[error("work package code already exists: {0}")]
    DuplicateCode(String),
    #[error("initiative {initiative_id} has reached max_concurrency {limit}")]
    ConcurrencyLimitReached { initiative_id: i64, limit: u32 },
    #[error("work package {work_package_id} already has an open decision")]
    OpenDecisionExists { work_package_id: i64 },
    #[error("work package {work_package_id} has no open decision")]
    OpenDecisionNotFound { work_package_id: i64 },
    #[error("decision {decision_id} is already resolved")]
    DecisionAlreadyResolved { decision_id: i64 },
    #[error("work package {work_package_id} is {status}; expected BLOCKED_ON_HUMAN")]
    WorkPackageNotBlocked {
        work_package_id: i64,
        status: WorkPackageStatus,
    },
    #[error("decision kind {kind:?} does not allow action {action:?}")]
    ResolutionNotAllowed {
        kind: DecisionKind,
        action: ResolutionActionKind,
    },
    #[error("action {action:?} requires a non-empty comment")]
    CommentRequired { action: ResolutionActionKind },
    #[error(
        "redline {reason} cannot be raised for work package {work_package_id} in state {status}"
    )]
    RedlineNotApplicable {
        work_package_id: i64,
        status: WorkPackageStatus,
        reason: &'static str,
    },
    #[error("pause/resume is not allowed for work package {work_package_id} in state {status}")]
    PauseNotAllowed {
        work_package_id: i64,
        status: WorkPackageStatus,
    },
    #[error("work package {work_package_id} is not paused")]
    NotPaused { work_package_id: i64 },
    #[error("work package {work_package_id} cannot register a session in state {status}")]
    SessionRegistrationNotAllowed {
        work_package_id: i64,
        status: WorkPackageStatus,
    },
    #[error("work package {work_package_id} already has an ACTIVE session for seat {seat}")]
    ActiveSessionExists {
        work_package_id: i64,
        seat: &'static str,
    },
    #[error("session {session_id} was not found in work package {work_package_id}")]
    SessionNotFound {
        work_package_id: i64,
        session_id: String,
    },
    #[error("session {session_id} in work package {work_package_id} is {status}, expected ACTIVE")]
    SessionNotActive {
        work_package_id: i64,
        session_id: String,
        status: SessionStatus,
    },
    #[error("work package {work_package_id} has no recorded heartbeat")]
    MissingHeartbeat { work_package_id: i64 },
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("corrupt persisted data: {0}")]
    CorruptData(String),
    #[error("SQLite refused WAL mode: got {0}")]
    JournalMode(String),
}
