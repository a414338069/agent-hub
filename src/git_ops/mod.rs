//! Real-Git workspace orchestration for Agent Hub.
//!
//! [`GitGateEngine`] is the high-level seam consumed by future HTTP/CLI
//! adapters. [`LocalGitEngine`] is the default implementation backed by the
//! local `git` executable. It keeps the user's main worktree untouched:
//! temporary branches are checked out only in dedicated worktrees, and merges
//! into the **集成分支** happen in a short-lived isolated worktree.

mod error;
mod local;
mod model;

pub use error::GitOpsError;
pub use local::{
    LocalGitEngine, MainMergeProbeCache, probe_initiative_main_merge_status,
    probe_initiatives_main_merge_status,
};
pub use model::{
    BranchSetup, CleanupReport, GateEvidence, GateLimits, GateOutcome, GitEngineConfig,
    MergeCompletion, MergeOutcome, PreparedWorktree, default_worktree_root,
};

use crate::hub::Hub;
use crate::model::{Initiative, WorkPackage};

/// High-level Git/worktree and mechanical-gate operations bound to a [`Hub`].
///
/// Conflict and gate failures are normal workflow outcomes returned as
/// [`MergeOutcome::Conflict`] / [`GateOutcome::Failed`]; infrastructure
/// failures, protected-branch violations and Hub invariant errors are
/// returned as [`GitOpsError`].
pub trait GitGateEngine {
    /// Idempotently ensure the **需求单** **集成分支** exists from its base.
    fn ensure_integration_branch(
        &self,
        hub: &Hub,
        initiative_id: i64,
    ) -> Result<BranchSetup, GitOpsError>;

    /// Allocate the package worktree/temporary branch, bind it in SQLite and
    /// claim the package. Any failed step rolls back allocation and binding.
    fn claim_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
    ) -> Result<WorkPackage, GitOpsError>;

    /// Run the deterministic mechanical gate and apply its result to the Hub
    /// state machine (`SubmissionReceived` → `GatePassed` / `GateFailed`).
    fn submit_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
        summary: &str,
    ) -> Result<GateOutcome, GitOpsError>;

    /// Merge a `MERGING` package into the isolated **集成分支** workspace.
    fn merge_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
    ) -> Result<MergeOutcome, GitOpsError>;

    /// Complete the initiative in the Hub, then perform fallback Git cleanup.
    fn complete_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<Initiative, GitOpsError>;

    /// Cancel the initiative and all non-terminal packages, then remove every
    /// temporary worktree/branch and clear bindings.
    fn cancel_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<Initiative, GitOpsError>;

    /// Manual second-level cleanup. Removes only temporary worktrees/branches
    /// belonging to the initiative; never deletes or merges protected branches.
    fn cleanup_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<CleanupReport, GitOpsError>;
}

/// Lock-free Git phases usable by the HTTP orchestrator.
///
/// These methods never touch a [`Hub`] or SQLite. The caller holds the Hub
/// mutex only around the short metadata/commit phases, and runs these
/// potentially slow methods in `spawn_blocking` without that mutex.
pub trait GitPhaseEngine: Send + Sync {
    /// Ensure the integration branch and allocate the package worktree/branch.
    fn prepare_claim(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<PreparedWorktree, GitOpsError>;

    /// Run the mechanical gate in the already prepared worktree.
    fn run_gate_phase(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
        prepared: &PreparedWorktree,
    ) -> Result<GateEvidence, GitOpsError>;

    /// Merge the package branch into the integration branch without touching Hub.
    fn merge_into_integration(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<MergeCompletion, GitOpsError>;

    /// Remove a worktree/branch created by [`Self::prepare_claim`].
    fn cleanup_prepared(
        &self,
        initiative: &Initiative,
        prepared: &PreparedWorktree,
    ) -> Result<CleanupReport, GitOpsError>;

    /// Remove the binding recorded on a package after a successful merge.
    fn cleanup_binding(
        &self,
        initiative: &Initiative,
        worktree_path: &str,
        branch_name: &str,
    ) -> Result<CleanupReport, GitOpsError>;

    /// Fallback cleanup of every temporary worktree/branch of an initiative.
    fn cleanup_all(&self, initiative: &Initiative) -> Result<CleanupReport, GitOpsError>;
}
