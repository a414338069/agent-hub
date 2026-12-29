//! Effective `PATH` handed to managed workers.
//!
//! GUI `.app` bundles on macOS start with a minimal `PATH`; the supervisor
//! merges the user's login-shell `PATH` (probed once and cached) plus the
//! well-known tool directories through [`HarnessEnv::macos_probe_path`].

use std::ffi::OsString;
use std::path::PathBuf;

use crate::harness::HarnessEnv;

/// Build the `PATH` value passed to every managed worker: detected tool
/// directories first, then the login-shell / process `PATH`, then fallbacks.
pub fn effective_path(env: &HarnessEnv) -> OsString {
    let process_path = std::env::var_os("PATH");
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(node) = &env.node_path {
        push_parent(&mut dirs, node);
    }
    for cli in [&env.pi_cli_path, &env.codex_cli_path, &env.claude_cli_path] {
        if let Some(cli) = cli {
            push_parent(&mut dirs, cli);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let list_dir = |dir: &std::path::Path| -> Vec<PathBuf> {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.is_dir())
                .collect()
        };
        let probe = HarnessEnv::macos_probe_path(
            cached_login_shell_path(),
            &env.home_dir,
            &list_dir,
        );
        for directory in probe.ordered(process_path.clone()) {
            dirs.push(directory);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(raw) = process_path.as_ref() {
            for directory in std::env::split_paths(raw) {
                dirs.push(directory);
            }
        }
    }

    let mut unique: Vec<PathBuf> = Vec::with_capacity(dirs.len());
    for directory in dirs {
        if directory.as_os_str().is_empty() || unique.contains(&directory) {
            continue;
        }
        unique.push(directory);
    }
    match std::env::join_paths(&unique) {
        Ok(joined) => joined,
        Err(_) => process_path.unwrap_or_default(),
    }
}

fn push_parent(dirs: &mut Vec<PathBuf>, executable: &std::path::Path) {
    if let Some(parent) = executable.parent()
        && !parent.as_os_str().is_empty()
    {
        dirs.push(parent.to_path_buf());
    }
}

#[cfg(target_os = "macos")]
fn cached_login_shell_path() -> Option<OsString> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Option<OsString>> = OnceLock::new();
    CACHE.get_or_init(probe_login_shell_path).clone()
}

#[cfg(target_os = "macos")]
fn probe_login_shell_path() -> Option<OsString> {
    use std::process::{Command, Stdio};
    const START: &str = "__AGENT_HUB_RUNNER_LOGIN_PATH__";
    const END: &str = "__AGENT_HUB_RUNNER_LOGIN_PATH_END__";
    let shell = std::env::var_os("SHELL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let output = Command::new(shell)
        .args(["-ilc", &format!("printf '{START}%s{END}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let start = text.find(START)? + START.len();
    let end = text[start..].find(END)? + start;
    let path = text[start..end].trim();
    if path.is_empty() {
        None
    } else {
        Some(OsString::from(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_path_prepends_detected_tool_directories_and_deduplicates() {
        let mut env = HarnessEnv::new(
            "/home/tester",
            "/local",
            None,
            "/cli/agent-hub",
            "http://127.0.0.1:7788",
            "/db/harness-prefs.json",
        );
        env.node_path = Some(PathBuf::from("/tools/node/bin/node"));
        env.pi_cli_path = Some(PathBuf::from("/tools/pi/bin/pi"));
        let raw = effective_path(&env);
        let entries: Vec<PathBuf> = std::env::split_paths(&raw).collect();
        assert_eq!(entries[0], PathBuf::from("/tools/node/bin"));
        assert_eq!(entries[1], PathBuf::from("/tools/pi/bin"));
        let mut deduped = entries.clone();
        deduped.dedup();
        assert_eq!(entries, deduped, "effective PATH must not contain duplicates");
        let process_entries: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|raw| std::env::split_paths(&raw).collect())
            .unwrap_or_default();
        for entry in process_entries {
            if !entry.as_os_str().is_empty() {
                assert!(
                    entries.contains(&entry),
                    "process PATH entry {entry:?} must survive in the worker PATH"
                );
            }
        }
    }
}
