//! Agent Hub domain core and local Git workspace engine.
//!
//! The crate exposes a single [`Hub`] facade over a SQLite WAL database. It
//! implements **需求单**, **蓝图**, **工作包**, **推进轮**, **裁决单**, **会话链**
//! and **接力单** rules. [`git_ops`] adds isolated worktrees, the mechanical
//! gate and integration-branch merging; HTTP/SSE, CLI, MCP and the Web board
//! belong to WP-03/WP-04.

pub mod cli;
pub mod config;
mod db;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod error;
pub mod git_ops;
pub mod harness;
mod hub;
pub mod mcp;
pub mod model;
pub mod notifier;
pub mod runner;
pub mod server;

pub use config::HubConfig;
pub use error::HubError;
pub use git_ops::{
    BranchSetup, CleanupReport, GateEvidence, GateLimits, GateOutcome, GitEngineConfig,
    GitGateEngine, GitOpsError, GitPhaseEngine, LocalGitEngine, MergeCompletion, MergeOutcome,
    PreparedWorktree, default_worktree_root,
};
pub use harness::{HarnessEnv, HarnessId, SeatPrefs, SeatRole};
pub use hub::Hub;
pub use model::*;
pub use notifier::{NoopNotifier, Notifier};
