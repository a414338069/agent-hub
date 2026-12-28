use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{Decision, WorkPackage};

/// Bounded evidence collection limits for the mechanical gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateLimits {
    /// Maximum number of unified-diff lines retained in `diff_preview`.
    pub max_diff_lines: usize,
    /// Maximum number of trailing characters retained for verification output
    /// and failure tails.
    pub max_output_chars: usize,
}

impl Default for GateLimits {
    fn default() -> Self {
        Self {
            max_diff_lines: 200,
            max_output_chars: 4_000,
        }
    }
}

/// Central worktree layout configuration. The root lives outside the target
/// repository by default so no sibling directories pollute the user's repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitEngineConfig {
    pub worktree_root: PathBuf,
    pub gate_limits: GateLimits,
}

impl GitEngineConfig {
    pub fn new(worktree_root: impl Into<PathBuf>) -> Self {
        Self {
            worktree_root: worktree_root.into(),
            gate_limits: GateLimits::default(),
        }
    }
}

impl Default for GitEngineConfig {
    fn default() -> Self {
        Self::new(default_worktree_root())
    }
}

/// Default concentrated root: `<system temp>/agent-hub/worktrees`.
pub fn default_worktree_root() -> PathBuf {
    std::env::temp_dir().join("agent-hub").join("worktrees")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchSetup {
    pub integration_branch: String,
    pub created: bool,
}

/// Deterministic evidence collected in the package worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateEvidence {
    pub passed: bool,
    pub clean: bool,
    pub commit_count: u32,
    /// Raw stdout of `git diff --stat <integration>..HEAD`.
    pub diff_stat: String,
    /// Bounded unified-diff preview.
    pub diff_preview: String,
    pub diff_truncated: bool,
    pub verify_cmd: Option<String>,
    pub verify_exit_code: Option<i32>,
    /// Bounded tail of stdout/stderr (empty when no `verify_cmd` is configured).
    pub verify_output: String,
    pub failure_reasons: Vec<String>,
}

impl GateEvidence {
    pub fn failure_summary(&self) -> String {
        if self.failure_reasons.is_empty() {
            "Mechanical gate failed without a recorded reason".to_owned()
        } else {
            self.failure_reasons.join(" | ")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOutcome {
    Passed {
        work_package: WorkPackage,
        evidence: GateEvidence,
    },
    Failed {
        work_package: WorkPackage,
        evidence: GateEvidence,
        decision: Option<Decision>,
    },
}

impl GateOutcome {
    pub fn work_package(&self) -> &WorkPackage {
        match self {
            Self::Passed { work_package, .. } | Self::Failed { work_package, .. } => work_package,
        }
    }

    pub fn evidence(&self) -> &GateEvidence {
        match self {
            Self::Passed { evidence, .. } | Self::Failed { evidence, .. } => evidence,
        }
    }

    pub fn decision(&self) -> Option<&Decision> {
        match self {
            Self::Passed { .. } => None,
            Self::Failed { decision, .. } => decision.as_ref(),
        }
    }

    pub fn is_passed(&self) -> bool {
        matches!(self, Self::Passed { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged {
        work_package: WorkPackage,
    },
    Conflict {
        work_package: WorkPackage,
        detail: String,
        decision: Option<Decision>,
    },
}

impl MergeOutcome {
    pub fn work_package(&self) -> &WorkPackage {
        match self {
            Self::Merged { work_package } | Self::Conflict { work_package, .. } => work_package,
        }
    }

    pub fn decision(&self) -> Option<&Decision> {
        match self {
            Self::Merged { .. } => None,
            Self::Conflict { decision, .. } => decision.as_ref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    pub worktree_path: PathBuf,
    pub branch_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeCompletion {
    Merged,
    Conflict { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupReport {
    pub removed_worktrees: Vec<PathBuf>,
    pub removed_branches: Vec<String>,
    pub cleared_bindings: usize,
    pub pruned: bool,
}
