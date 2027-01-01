//! Harness assembly core: probing, previewing, applying and uninstalling
//! MCP configuration, seat skills and the DSH bridge plugin.

pub mod adapters;
pub mod assets;
pub mod env;
pub mod model;

pub use adapters::{
    AppliedChange, ApplyOutcome, BridgeStatus, ChangeAction, ChangePlan, HarnessError,
    HarnessStatus, McpStatus, PlannedChange, SkillStatus, UninstallOutcome, apply, load_prefs,
    local_timestamp, plan_apply, plan_uninstall, probe, probe_all, save_prefs, uninstall,
    validate_claude_config_dir, validate_codex_home, validate_dsh_home,
};
pub use env::{CliTool, DetectOptions, DetectedClis, HarnessEnv, ProbePath};
pub use model::{HarnessId, RunnerConfig, SeatPrefs, SeatRole, WorkflowProfile};
