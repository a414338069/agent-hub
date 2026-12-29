//! Cross-platform local CLI worker supervision.
//!
//! A [`RunnerSupervisor`] reconciles seat preferences against installed
//! prerequisites, owns one [`ManagedChild`] process tree per managed runner
//! and restarts crashed workers with backoff before tripping a circuit breaker.

pub mod child;
mod logbuf;
pub mod path;
pub mod registry;
pub mod supervisor;

pub use child::{ChildExit, ManagedChild};
pub use logbuf::{LogBuffer, RunnerLogEntry};
pub use registry::{RUNNER_IDS, bridge_worker_candidates, is_runner, runner_cli_path};
pub use supervisor::{
    RunnerEffectiveConfig, RunnerError, RunnerInfo, RunnerLogsPayload, RunnerSettings,
    RunnerState, RunnerSupervisor, RunnerSupervisorConfig, RunnersStatusPayload,
};
