use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::{GitOpsError, HubError};

/// Structured error returned by every HTTP handler.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "validation_error", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "error": {
                "code": self.code,
                "message": self.message,
            }
        });
        (self.status, Json(body)).into_response()
    }
}

impl From<HubError> for ApiError {
    fn from(error: HubError) -> Self {
        let message = error.to_string();
        match error {
            HubError::Validation(_) => Self::bad_request(message),
            HubError::Forbidden(_) => Self::forbidden(message),
            HubError::NotFound { .. } | HubError::SessionNotFound { .. } => {
                Self::not_found(message)
            }
            HubError::DagCycle { .. }
            | HubError::CrossInitiativeDependency { .. }
            | HubError::UnknownDependency { .. }
            | HubError::CommentRequired { .. } => Self::bad_request(message),
            HubError::InvalidTransition { .. }
            | HubError::WorkPackagePaused { .. }
            | HubError::InitiativePaused { .. }
            | HubError::GloballyPaused
            | HubError::InitiativeNotActive { .. }
            | HubError::BlueprintLocked { .. }
            | HubError::BlueprintAlreadyLocked { .. }
            | HubError::DuplicateCode(_)
            | HubError::ConcurrencyLimitReached { .. }
            | HubError::OpenDecisionExists { .. }
            | HubError::OpenDecisionNotFound { .. }
            | HubError::DecisionAlreadyResolved { .. }
            | HubError::WorkPackageNotBlocked { .. }
            | HubError::ResolutionNotAllowed { .. }
            | HubError::RedlineNotApplicable { .. }
            | HubError::PauseNotAllowed { .. }
            | HubError::NotPaused { .. }
            | HubError::SessionRegistrationNotAllowed { .. }
            | HubError::ActiveSessionExists { .. }
            | HubError::SessionNotActive { .. }
            | HubError::MissingHeartbeat { .. } => Self::conflict("conflict", message),
            HubError::Database(_)
            | HubError::Serialization(_)
            | HubError::CorruptData(_)
            | HubError::JournalMode(_) => Self::internal(message),
        }
    }
}

impl From<GitOpsError> for ApiError {
    fn from(error: GitOpsError) -> Self {
        let message = error.to_string();
        match error {
            GitOpsError::Hub(hub_error) => hub_error.into(),
            GitOpsError::Validation(_) => Self::bad_request(message),
            GitOpsError::ProtectedBranch(_) => {
                Self::new(StatusCode::FORBIDDEN, "protected_branch", message)
            }
            GitOpsError::MissingWorktreeBinding { .. }
            | GitOpsError::WorktreePathExists(_)
            | GitOpsError::BranchAlreadyExists(_)
            | GitOpsError::IntegrationBranchCheckedOut { .. } => {
                Self::conflict("git_conflict", message)
            }
            GitOpsError::GitCommand { .. }
            | GitOpsError::Spawn { .. }
            | GitOpsError::Io { .. }
            | GitOpsError::Serialization(_)
            | GitOpsError::Cleanup { .. } => {
                Self::new(StatusCode::INTERNAL_SERVER_ERROR, "git_error", message)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_errors_map_to_semantic_http_statuses() {
        assert_eq!(
            ApiError::from(HubError::Validation("bad".into())).status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            ApiError::from(HubError::Forbidden("no".into())).status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ApiError::from(HubError::NotFound {
                entity: "initiative",
                id: "9".into()
            })
            .status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            ApiError::from(HubError::DuplicateCode("REQ-001".into())).status,
            StatusCode::CONFLICT
        );
        assert_eq!(
            ApiError::from(HubError::Serialization("broken".into())).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn git_errors_map_to_semantic_http_statuses() {
        assert_eq!(
            ApiError::from(GitOpsError::Validation("bad".into())).status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            ApiError::from(GitOpsError::ProtectedBranch("main".into())).status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ApiError::from(GitOpsError::MissingWorktreeBinding { work_package_id: 1 }).status,
            StatusCode::CONFLICT
        );
        assert_eq!(
            ApiError::from(GitOpsError::Serialization("broken".into())).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[tokio::test]
    async fn error_body_is_structured_json() {
        let response = ApiError::bad_request("title is required").into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 16)
            .await
            .expect("read body");
        let value: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(value["error"]["code"], "validation_error");
        assert_eq!(value["error"]["message"], "title is required");
    }
}
