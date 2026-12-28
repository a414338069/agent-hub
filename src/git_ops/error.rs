use std::path::PathBuf;

use thiserror::Error;

use crate::error::HubError;

#[derive(Debug, Error)]
pub enum GitOpsError {
    #[error("git {operation} failed in {} (exit code {code:?}): {stderr}", .cwd.display())]
    GitCommand {
        operation: String,
        cwd: PathBuf,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    #[error("failed to start {operation} in {}: {source}", .cwd.display())]
    Spawn {
        operation: String,
        cwd: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("filesystem error while {context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid git workspace input: {0}")]
    Validation(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("hub error: {0}")]
    Hub(#[from] HubError),
    #[error("work package {work_package_id} has no worktree binding")]
    MissingWorktreeBinding { work_package_id: i64 },
    #[error("worktree path already exists: {}", .0.display())]
    WorktreePathExists(PathBuf),
    #[error("branch already exists: {0}")]
    BranchAlreadyExists(String),
    #[error(
        "integration branch {branch} is checked out in worktree {}; refusing to touch it",
        .worktree.display()
    )]
    IntegrationBranchCheckedOut { branch: String, worktree: PathBuf },
    #[error("refusing to delete or modify protected branch: {0}")]
    ProtectedBranch(String),
    #[error("cleanup failed: {}", .errors.join(" | "))]
    Cleanup { errors: Vec<String> },
}
