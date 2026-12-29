//! Registry of background-managed CLI runners and where their bridge workers
//! live on disk.

use std::path::PathBuf;

use crate::harness::{HarnessEnv, HarnessId};

/// The three CLI runners that can be launched in the background by the
/// supervisor. DSH Desktop is managed by its own embedded runtime.
pub const RUNNER_IDS: [HarnessId; 3] = [
    HarnessId::PiAgent,
    HarnessId::CodexCli,
    HarnessId::ClaudeCode,
];

pub fn is_runner(id: HarnessId) -> bool {
    RUNNER_IDS.contains(&id)
}

/// Detected CLI executable that the bridge worker drives for this runner.
pub fn runner_cli_path(env: &HarnessEnv, id: HarnessId) -> Option<PathBuf> {
    match id {
        HarnessId::PiAgent => env.pi_cli_path.clone(),
        HarnessId::CodexCli => env.codex_cli_path.clone(),
        HarnessId::ClaudeCode => env.claude_cli_path.clone(),
        _ => None,
    }
}

/// Human-readable CLI name used in missing-prerequisite diagnostics.
pub fn runner_cli_name(id: HarnessId) -> &'static str {
    match id {
        HarnessId::PiAgent => "pi",
        HarnessId::CodexCli => "codex",
        HarnessId::ClaudeCode => "claude",
        _ => "runner",
    }
}

/// Candidate locations of the released bridge worker entry point, in lookup
/// order. The Pi bridge is released below `<pi_agent_dir>/extensions/`; the
/// Codex bridge is released below `<local_appdata>/agent-hub/codex-hub-bridge`
/// (with `<codex_home>/extensions/codex-hub-bridge` kept as a legacy fallback);
/// the Claude bridge is released by WP-V06-05 below
/// `<local_appdata>/agent-hub/claude-hub-bridge` (with
/// `<claude_config_dir>/extensions/claude-hub-bridge` kept as a legacy
/// fallback).
pub fn bridge_worker_candidates(env: &HarnessEnv, id: HarnessId) -> Vec<PathBuf> {
    match id {
        HarnessId::PiAgent => vec![
            env.pi_agent_dir
                .join("extensions")
                .join("pi-hub-bridge")
                .join("worker.mjs"),
        ],
        HarnessId::CodexCli => vec![
            env.local_appdata
                .join("agent-hub")
                .join("codex-hub-bridge")
                .join("worker.mjs"),
            env.codex_home
                .join("extensions")
                .join("codex-hub-bridge")
                .join("worker.mjs"),
        ],
        HarnessId::ClaudeCode => vec![
            env.local_appdata
                .join("agent-hub")
                .join("claude-hub-bridge")
                .join("worker.mjs"),
            env.claude_config_dir
                .join("extensions")
                .join("claude-hub-bridge")
                .join("worker.mjs"),
        ],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_covers_only_the_three_managed_cli_runners() {
        assert!(is_runner(HarnessId::PiAgent));
        assert!(is_runner(HarnessId::CodexCli));
        assert!(is_runner(HarnessId::ClaudeCode));
        assert!(!is_runner(HarnessId::DshDesktop));
        assert!(!is_runner(HarnessId::Antigravity));
        assert_eq!(RUNNER_IDS.len(), 3);
    }

    #[test]
    fn pi_bridge_candidates_point_at_the_released_extension_worker() {
        let env = HarnessEnv::new(
            "/home/tester",
            "/local",
            None,
            "/cli/agent-hub",
            "http://127.0.0.1:7788",
            "/db/harness-prefs.json",
        )
        .with_pi_agent_dir(Some(PathBuf::from("/custom/pi-agent")));
        let candidates = bridge_worker_candidates(&env, HarnessId::PiAgent);
        assert_eq!(
            candidates,
            vec![PathBuf::from(
                "/custom/pi-agent/extensions/pi-hub-bridge/worker.mjs"
            )]
        );
        assert!(!bridge_worker_candidates(&env, HarnessId::CodexCli).is_empty());
        assert!(!bridge_worker_candidates(&env, HarnessId::ClaudeCode).is_empty());
        assert!(bridge_worker_candidates(&env, HarnessId::DshDesktop).is_empty());
    }

    #[test]
    fn codex_bridge_candidates_prefer_the_managed_data_directory() {
        let env = HarnessEnv::new(
            "/home/tester",
            "/local",
            None,
            "/cli/agent-hub",
            "http://127.0.0.1:7788",
            "/db/harness-prefs.json",
        );
        let candidates = bridge_worker_candidates(&env, HarnessId::CodexCli);
        assert_eq!(
            candidates.first().map(PathBuf::as_path),
            Some(
                PathBuf::from("/local/agent-hub/codex-hub-bridge/worker.mjs").as_path()
            )
        );
        assert!(candidates[1].ends_with("codex-hub-bridge/worker.mjs"));
    }

    #[test]
    fn claude_bridge_candidates_prefer_the_managed_data_directory() {
        let env = HarnessEnv::new(
            "/home/tester",
            "/local",
            None,
            "/cli/agent-hub",
            "http://127.0.0.1:7788",
            "/db/harness-prefs.json",
        );
        let candidates = bridge_worker_candidates(&env, HarnessId::ClaudeCode);
        assert_eq!(
            candidates.first().map(PathBuf::as_path),
            Some(
                PathBuf::from("/local/agent-hub/claude-hub-bridge/worker.mjs").as_path()
            )
        );
        assert!(candidates[1].ends_with("claude-hub-bridge/worker.mjs"));
    }
}
