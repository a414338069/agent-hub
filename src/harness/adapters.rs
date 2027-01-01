//! Harness adapters: read-only probing, previews, atomic writes and removal.
//!
//! All paths come from [`HarnessEnv`]; this module never falls back to the
//! host's real configuration directories.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use crate::harness::assets::{
    BRIDGE_DIR_NAME, BRIDGE_RUNTIME_FILE_COUNT, CLAUDE_BRIDGE_DIR_NAME,
    CLAUDE_BRIDGE_RUNTIME_FILE_COUNT, CODEX_BRIDGE_DIR_NAME, CODEX_BRIDGE_RUNTIME_FILE_COUNT,
    PI_BRIDGE_DIR_NAME, PI_BRIDGE_RUNTIME_FILE_COUNT, bridge_files, claude_bridge_files,
    codex_bridge_files, pi_bridge_files, render_bridge_patch, skill_source,
};
use crate::harness::env::HarnessEnv;
use crate::harness::model::{HarnessId, SeatPrefs, SeatRole};

const MCP_SERVER_KEY: &str = "agent-hub";
const BRIDGE_PATCH_FILE: &str = "cordis.patch.yml";
const BRIDGE_PLUGIN_NAME: &str = "dsh-hub-bridge";
const DSH_PROFILE_NAME: &str = "desktop";
const DSH_MCP_BEGIN_MARKER: &str = "# >>> agent-hub-mcp (managed by Agent Hub) >>>";
const DSH_MCP_END_MARKER: &str = "# <<< agent-hub-mcp <<<";
const DSH_MCP_SERVER_ID: &str = "mcp-server-agent-hub";
const DSH_MCP_SERVER_PLUGIN: &str = "@deepseek-ai/dsh-mcp-manager/server";
const PI_MCP_CONFIG_FILE: &str = "mcp.json";
const PI_MCP_EXPOSURE: &str = "direct";
const DSH_UNINSTALL_MANUAL_STEP: &str =
    "在 DSH Desktop 的 Plugins 页面卸载 dsh-hub-bridge 插件（Agent Hub 不修改 DSH profile）";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error("invalid harness configuration file {}: {detail}", path.display())]
    InvalidConfig { path: PathBuf, detail: String },
    #[error("cannot read or write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid request: {0}")]
    Validation(String),
    #[error("cannot format local timestamp: {0}")]
    Timestamp(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpStatus {
    pub configured: bool,
    pub configured_url: Option<String>,
    pub url_mismatch: bool,
    pub configured_command: Option<String>,
}

impl McpStatus {
    fn not_configured() -> Self {
        Self {
            configured: false,
            configured_url: None,
            url_mismatch: false,
            configured_command: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillStatus {
    pub skill: String,
    pub seat: SeatRole,
    pub path: PathBuf,
    pub installed: bool,
    pub matches_embedded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeStatus {
    pub dir: PathBuf,
    pub released: bool,
    pub plugin_installed: bool,
    pub plugin_spec: Option<String>,
    pub plugin_enabled: bool,
    pub is_dev_link: bool,
    pub dsh_cli_path: Option<PathBuf>,
}

/// Read-only status of the Pi Agent extension directory
/// (`<pi_agent_dir>/extensions/pi-hub-bridge`). `released` is true only when
/// every embedded `pi-hub-bridge` runtime file is present and byte-identical.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionStatus {
    pub dir: PathBuf,
    /// The extension directory exists and contains at least one file.
    pub installed: bool,
    /// Number of files currently present below `dir` (recursive).
    pub files: usize,
    /// Whether the directory content matches the embedded extension assets.
    pub released: bool,
}

/// Read-only status of the released Codex CLI / Claude Code bridge worker
/// directory (`<local_appdata>/agent-hub/codex-hub-bridge` or
/// `<local_appdata>/agent-hub/claude-hub-bridge`). `released` is true only
/// when every embedded bridge runtime file is present and byte-identical.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkerStatus {
    pub dir: PathBuf,
    /// The bridge directory exists and contains at least one file.
    pub installed: bool,
    /// Number of files currently present below `dir` (recursive).
    pub files: usize,
    /// Whether the directory content matches the embedded bridge worker assets.
    pub released: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HarnessStatus {
    pub harness: HarnessId,
    pub label: String,
    pub client_detected: bool,
    pub config_path: Option<PathBuf>,
    pub config_exists: bool,
    pub config_invalid: Option<String>,
    pub mcp: Option<McpStatus>,
    /// Whether this harness supports Agent Hub-managed MCP assembly
    /// ([`HarnessId::supports_mcp`]).
    #[serde(default)]
    pub mcp_supported: bool,
    pub skills: Vec<SkillStatus>,
    pub bridge: Option<BridgeStatus>,
    /// Detected `pi` CLI path (Pi Agent only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<PathBuf>,
    /// Pi Agent extension directory status (Pi Agent only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<ExtensionStatus>,
    /// Codex CLI / Claude Code bridge worker directory status (CodexCli and ClaudeCode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    Create,
    Update,
    Delete,
    Release,
    Unchanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedChange {
    pub path: PathBuf,
    pub action: ChangeAction,
    pub exists: bool,
    pub changed: bool,
    pub backup: Option<String>,
    pub content: Option<String>,
    pub summary: String,
    pub files: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangePlan {
    pub harness: HarnessId,
    pub seat: Option<SeatRole>,
    pub changes: Vec<PlannedChange>,
    pub manual_steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedChange {
    pub path: PathBuf,
    pub action: ChangeAction,
    pub changed: bool,
    pub backup: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub applied: Vec<AppliedChange>,
    pub backups: Vec<PathBuf>,
    pub manual_steps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UninstallOutcome {
    pub removed: Vec<AppliedChange>,
    pub backups: Vec<PathBuf>,
    pub manual_steps: Vec<String>,
}

enum ApplyPayload {
    WriteFile {
        target: PathBuf,
        full: String,
    },
    WriteSkill {
        target: PathBuf,
        content: &'static str,
    },
    ReleaseBridge {
        dir: PathBuf,
    },
    ReleasePiBridge {
        dir: PathBuf,
    },
    ReleaseCodexBridge {
        dir: PathBuf,
    },
    ReleaseClaudeBridge {
        dir: PathBuf,
    },
}

struct ApplyStep {
    planned: PlannedChange,
    payload: ApplyPayload,
}

struct ApplyComputation {
    plan: ChangePlan,
    steps: Vec<ApplyStep>,
}

struct McpUpsert {
    full: String,
    preview: Option<String>,
    manual_preserved: bool,
}

enum UninstallAction {
    RemoveMcp { target: PathBuf, full: String },
    RemoveSkillDir { dir: PathBuf, backup_root: PathBuf },
}

struct UninstallStep {
    planned: PlannedChange,
    action: UninstallAction,
}

struct UninstallComputation {
    plan: ChangePlan,
    steps: Vec<UninstallStep>,
}

/// Probe one harness without creating or modifying anything.
pub fn probe(
    env: &HarnessEnv,
    id: HarnessId,
    dsh_home_override: Option<&Path>,
) -> Result<HarnessStatus, HarnessError> {
    let effective_dsh = env.effective_dsh_home(dsh_home_override);
    let config = config_path_for(env, id, effective_dsh.as_deref());

    let mut config_exists = false;
    let mut config_invalid = None;
    let mut mcp = None;

    if let Some(path) = config.as_ref() {
        match id {
            HarnessId::Antigravity | HarnessId::ClaudeCode => match read_existing_bytes(path)? {
                None => mcp = Some(McpStatus::not_configured()),
                Some(bytes) => {
                    config_exists = true;
                    match decode_text_for_probe(&bytes) {
                        Err(detail) => {
                            config_invalid = Some(detail);
                            mcp = Some(McpStatus::not_configured());
                        }
                        Ok(text) => match parse_json_probe(&text, &env.hub_url) {
                            Ok(status) => mcp = Some(status),
                            Err(detail) => {
                                config_invalid = Some(detail);
                                mcp = Some(McpStatus::not_configured());
                            }
                        },
                    }
                }
            },
            HarnessId::CodexCli => match read_existing_bytes(path)? {
                None => mcp = Some(McpStatus::not_configured()),
                Some(bytes) => {
                    config_exists = true;
                    match decode_text_for_probe(&bytes) {
                        Err(detail) => {
                            config_invalid = Some(detail);
                            mcp = Some(McpStatus::not_configured());
                        }
                        Ok(text) => match parse_toml_probe(&text, &env.hub_url) {
                            Ok(status) => mcp = Some(status),
                            Err(detail) => {
                                config_invalid = Some(detail);
                                mcp = Some(McpStatus::not_configured());
                            }
                        },
                    }
                }
            },
            HarnessId::DshDesktop => match read_existing_bytes(path)? {
                None => mcp = Some(McpStatus::not_configured()),
                Some(bytes) => {
                    config_exists = true;
                    match decode_text_for_probe(&bytes) {
                        Err(detail) => {
                            config_invalid = Some(detail);
                            mcp = Some(McpStatus::not_configured());
                        }
                        Ok(text) => match parse_dsh_mcp_probe(&text, &env.hub_url) {
                            Ok(status) => mcp = Some(status),
                            Err(detail) => {
                                config_invalid = Some(detail);
                                mcp = Some(McpStatus::not_configured());
                            }
                        },
                    }
                }
            },
            HarnessId::PiAgent => match read_existing_bytes(path)? {
                None => mcp = Some(McpStatus::not_configured()),
                Some(bytes) => {
                    config_exists = true;
                    match decode_text_for_probe(&bytes) {
                        Err(detail) => {
                            config_invalid = Some(detail);
                            mcp = Some(McpStatus::not_configured());
                        }
                        Ok(text) => match parse_json_probe(&text, &env.hub_url) {
                            Ok(status) => mcp = Some(status),
                            Err(detail) => {
                                config_invalid = Some(detail);
                                mcp = Some(McpStatus::not_configured());
                            }
                        },
                    }
                }
            },
        }
    }

    let skills = match skills_root_for(env, id, effective_dsh.as_deref()) {
        Some(root) => {
            let mut skills = Vec::with_capacity(SeatRole::ALL.len());
            for role in SeatRole::ALL {
                let path = skill_path(&root, role);
                let installed = path.is_file();
                let matches_embedded = if installed {
                    let bytes = fs::read(&path).map_err(|source| HarnessError::Io {
                        path: path.clone(),
                        source,
                    })?;
                    let embedded = skill_source(role)?;
                    normalize_crlf(&bytes) == normalize_crlf(embedded.as_bytes())
                } else {
                    false
                };
                skills.push(SkillStatus {
                    skill: role.skill().to_owned(),
                    seat: role,
                    path,
                    installed,
                    matches_embedded,
                });
            }
            skills
        }
        None => Vec::new(),
    };

    let client_detected = match id {
        HarnessId::Antigravity => env.home_dir.join(".gemini").is_dir(),
        HarnessId::ClaudeCode => {
            env.claude_config_dir.is_dir() || env.claude_config_path().exists()
        }
        HarnessId::CodexCli => env.codex_home.is_dir() || env.codex_config_path().is_file(),
        HarnessId::DshDesktop => effective_dsh.as_deref().is_some_and(Path::is_dir),
        HarnessId::PiAgent => {
            env.pi_agent_dir.is_dir() || env.pi_cli_path.as_deref().is_some_and(|cli| cli.is_file())
        }
    };

    let bridge = if id == HarnessId::DshDesktop {
        let dir = bridge_dir(env);
        let released = bridge_released(&dir, &env.hub_url)?;
        let profile = read_profile_plugin_status(env, effective_dsh.as_deref());
        Some(BridgeStatus {
            dir,
            released,
            plugin_installed: profile.plugin_installed,
            plugin_spec: profile.plugin_spec,
            plugin_enabled: profile.plugin_enabled,
            is_dev_link: profile.is_dev_link,
            dsh_cli_path: available_dsh_cli_path(env),
        })
    } else {
        None
    };

    let extension = if id == HarnessId::PiAgent {
        let dir = pi_extension_dir(env);
        let files = count_files_recursive(&dir)?;
        let released = pi_extension_released(&dir)?;
        Some(ExtensionStatus {
            installed: files > 0,
            files,
            released,
            dir,
        })
    } else {
        None
    };

    let worker = match id {
        HarnessId::CodexCli | HarnessId::ClaudeCode => {
            let dir = if id == HarnessId::CodexCli {
                codex_bridge_dir(env)
            } else {
                claude_bridge_dir(env)
            };
            let files = count_files_recursive(&dir)?;
            let released = if id == HarnessId::CodexCli {
                codex_bridge_released(&dir)?
            } else {
                claude_bridge_released(&dir)?
            };
            Some(WorkerStatus {
                installed: files > 0,
                files,
                released,
                dir,
            })
        }
        _ => None,
    };

    let cli_path = match id {
        HarnessId::PiAgent => env.pi_cli_path.as_ref(),
        HarnessId::CodexCli => env.codex_cli_path.as_ref(),
        HarnessId::ClaudeCode => env.claude_cli_path.as_ref(),
        _ => None,
    }
    .filter(|path| path.is_file())
    .cloned();

    Ok(HarnessStatus {
        harness: id,
        label: id.label().to_owned(),
        client_detected,
        config_path: config,
        config_exists,
        config_invalid,
        mcp,
        mcp_supported: id.supports_mcp(),
        skills,
        bridge,
        cli_path,
        extension,
        worker,
    })
}

/// Probe every harness in [`HarnessId::ALL`] order.
pub fn probe_all(
    env: &HarnessEnv,
    dsh_home_override: Option<&Path>,
) -> Result<Vec<HarnessStatus>, HarnessError> {
    HarnessId::ALL
        .iter()
        .map(|id| probe(env, *id, dsh_home_override))
        .collect()
}

/// Preview an apply operation without touching the filesystem.
pub fn plan_apply(
    env: &HarnessEnv,
    id: HarnessId,
    seat: SeatRole,
    dsh_home_override: Option<&Path>,
) -> Result<ChangePlan, HarnessError> {
    Ok(compute_apply(env, id, seat, dsh_home_override)?.plan)
}

/// Apply MCP configuration, one seat skill and (for DSH + TechLead) the bridge.
pub fn apply(
    env: &HarnessEnv,
    id: HarnessId,
    seat: SeatRole,
    dsh_home_override: Option<&Path>,
) -> Result<ApplyOutcome, HarnessError> {
    let ApplyComputation { plan, steps } = compute_apply(env, id, seat, dsh_home_override)?;
    let mut applied = Vec::new();
    let mut backups = Vec::new();

    for step in steps {
        let planned = step.planned;
        if !planned.changed {
            applied.push(AppliedChange {
                path: planned.path,
                action: planned.action,
                changed: false,
                backup: None,
            });
            continue;
        }
        match step.payload {
            ApplyPayload::WriteFile { target, full } => {
                let backup = backup_for_planned(&planned, &target)?;
                atomic_write_bytes(&target, full.as_bytes())?;
                if let Some(path) = &backup {
                    backups.push(path.clone());
                }
                applied.push(AppliedChange {
                    path: target,
                    action: planned.action,
                    changed: true,
                    backup,
                });
            }
            ApplyPayload::WriteSkill { target, content } => {
                let backup = backup_for_planned(&planned, &target)?;
                atomic_write_bytes(&target, content.as_bytes())?;
                if let Some(path) = &backup {
                    backups.push(path.clone());
                }
                applied.push(AppliedChange {
                    path: target,
                    action: planned.action,
                    changed: true,
                    backup,
                });
            }
            ApplyPayload::ReleaseBridge { dir } => {
                fs::create_dir_all(&dir).map_err(|source| HarnessError::Io {
                    path: dir.clone(),
                    source,
                })?;
                for (relative, bytes) in expected_bridge_files(&env.hub_url)? {
                    atomic_write_bytes(&dir.join(relative), &bytes)?;
                }
                applied.push(AppliedChange {
                    path: dir,
                    action: planned.action,
                    changed: true,
                    backup: None,
                });
            }
            ApplyPayload::ReleasePiBridge { dir } => {
                fs::create_dir_all(&dir).map_err(|source| HarnessError::Io {
                    path: dir.clone(),
                    source,
                })?;
                for (relative, bytes) in expected_pi_bridge_files()? {
                    atomic_write_bytes(&dir.join(relative), &bytes)?;
                }
                applied.push(AppliedChange {
                    path: dir,
                    action: planned.action,
                    changed: true,
                    backup: None,
                });
            }
            ApplyPayload::ReleaseCodexBridge { dir } => {
                fs::create_dir_all(&dir).map_err(|source| HarnessError::Io {
                    path: dir.clone(),
                    source,
                })?;
                for (relative, bytes) in expected_codex_bridge_files()? {
                    atomic_write_bytes(&dir.join(relative), &bytes)?;
                }
                applied.push(AppliedChange {
                    path: dir,
                    action: planned.action,
                    changed: true,
                    backup: None,
                });
            }
            ApplyPayload::ReleaseClaudeBridge { dir } => {
                fs::create_dir_all(&dir).map_err(|source| HarnessError::Io {
                    path: dir.clone(),
                    source,
                })?;
                for (relative, bytes) in expected_claude_bridge_files()? {
                    atomic_write_bytes(&dir.join(relative), &bytes)?;
                }
                applied.push(AppliedChange {
                    path: dir,
                    action: planned.action,
                    changed: true,
                    backup: None,
                });
            }
        }
    }

    let manual_steps = if id == HarnessId::DshDesktop && seat == SeatRole::TechLead {
        let effective_dsh = env.effective_dsh_home(dsh_home_override);
        apply_dsh_bridge_plugin(env, effective_dsh.as_deref(), &bridge_dir(env))
    } else {
        plan.manual_steps
    };

    Ok(ApplyOutcome {
        applied,
        backups,
        manual_steps,
    })
}

/// Preview an uninstall operation without touching the filesystem.
pub fn plan_uninstall(
    env: &HarnessEnv,
    id: HarnessId,
    seat: Option<SeatRole>,
    dsh_home_override: Option<&Path>,
) -> Result<ChangePlan, HarnessError> {
    Ok(compute_uninstall(env, id, seat, dsh_home_override)?.plan)
}

/// Remove the MCP entry and/or seat skills, keeping backups outside skill roots.
pub fn uninstall(
    env: &HarnessEnv,
    id: HarnessId,
    seat: Option<SeatRole>,
    dsh_home_override: Option<&Path>,
) -> Result<UninstallOutcome, HarnessError> {
    let UninstallComputation { plan, steps } = compute_uninstall(env, id, seat, dsh_home_override)?;
    let mut removed = Vec::new();
    let mut backups = Vec::new();

    for step in steps {
        let planned = step.planned;
        match step.action {
            UninstallAction::RemoveMcp { target, full } => {
                let backup = backup_for_planned(&planned, &target)?
                    .expect("planned MCP removal always carries a backup name");
                atomic_write_bytes(&target, full.as_bytes())?;
                backups.push(backup.clone());
                removed.push(AppliedChange {
                    path: target,
                    action: ChangeAction::Update,
                    changed: true,
                    backup: Some(backup),
                });
            }
            UninstallAction::RemoveSkillDir { dir, backup_root } => {
                let base_name = planned
                    .backup
                    .clone()
                    .unwrap_or_else(|| backup_base_name(&dir, &local_timestamp()));
                fs::create_dir_all(&backup_root).map_err(|source| HarnessError::Io {
                    path: backup_root.clone(),
                    source,
                })?;
                let backup = unique_backup_path(&backup_root, &base_name);
                if let Err(error) = copy_dir_recursive(&dir, &backup) {
                    let _ = fs::remove_dir_all(&backup);
                    return Err(error);
                }
                fs::remove_dir_all(&dir).map_err(|source| HarnessError::Io {
                    path: dir.clone(),
                    source,
                })?;
                backups.push(backup.clone());
                removed.push(AppliedChange {
                    path: dir,
                    action: ChangeAction::Delete,
                    changed: true,
                    backup: Some(backup),
                });
            }
        }
    }

    let manual_steps = if id == HarnessId::DshDesktop && seat != Some(SeatRole::Architect) {
        let effective_dsh = env.effective_dsh_home(dsh_home_override);
        uninstall_dsh_bridge_plugin(env, effective_dsh.as_deref())
    } else {
        plan.manual_steps
    };

    Ok(UninstallOutcome {
        removed,
        backups,
        manual_steps,
    })
}

/// Load seat preferences; missing or corrupt files fall back to defaults.
pub fn load_prefs(path: &Path) -> SeatPrefs {
    let Ok(text) = fs::read_to_string(path) else {
        return SeatPrefs::default();
    };
    serde_json::from_str::<SeatPrefs>(&text).unwrap_or_default()
}

/// Atomically persist seat preferences as pretty JSON with a trailing newline.
pub fn save_prefs(path: &Path, prefs: &SeatPrefs) -> Result<(), HarnessError> {
    let mut text = serde_json::to_string_pretty(prefs)
        .map_err(|error| invalid_config(path, format!("cannot serialize preferences: {error}")))?;
    text.push('\n');
    atomic_write_bytes(path, text.as_bytes())
}

/// Validate an optional `dsh_home` request value.
pub fn validate_dsh_home(value: Option<&str>) -> Result<Option<PathBuf>, HarnessError> {
    validate_directory_override("dsh_home", value)
}

/// Validate an optional `pi_agent_dir` request value.
pub fn validate_pi_agent_dir(value: Option<&str>) -> Result<Option<PathBuf>, HarnessError> {
    validate_directory_override("pi_agent_dir", value)
}

/// Validate an optional `codex_home` request value.
pub fn validate_codex_home(value: Option<&str>) -> Result<Option<PathBuf>, HarnessError> {
    validate_directory_override("codex_home", value)
}

/// Validate an optional `claude_config_dir` request value.
pub fn validate_claude_config_dir(value: Option<&str>) -> Result<Option<PathBuf>, HarnessError> {
    validate_directory_override("claude_config_dir", value)
}

fn validate_directory_override(
    field: &str,
    value: Option<&str>,
) -> Result<Option<PathBuf>, HarnessError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(HarnessError::Validation(format!(
            "{field} must be an absolute path: {trimmed}"
        )));
    }
    Ok(Some(path))
}

/// Local timestamp formatted as `YYYYMMDD-HHMMSS`, falling back to UTC and
/// finally to unix seconds so the shape is always `\d{8}-\d{6}`.
#[allow(deprecated)]
pub fn local_timestamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    match time::format_description::parse("[year][month][day]-[hour][minute][second]") {
        Ok(format) => now
            .format(&format)
            .unwrap_or_else(|_| fallback_timestamp(now.unix_timestamp())),
        Err(_) => fallback_timestamp(now.unix_timestamp()),
    }
}

fn fallback_timestamp(unix_seconds: i64) -> String {
    let value = u64::try_from(unix_seconds).unwrap_or_else(|_| unix_seconds.unsigned_abs());
    let value = u128::from(value) % 100_000_000_000_000u128;
    format!("{:08}-{:06}", value / 1_000_000, value % 1_000_000)
}

fn compute_apply(
    env: &HarnessEnv,
    id: HarnessId,
    seat: SeatRole,
    dsh_home_override: Option<&Path>,
) -> Result<ApplyComputation, HarnessError> {
    let effective_dsh = env.effective_dsh_home(dsh_home_override);
    if id == HarnessId::DshDesktop && effective_dsh.is_none() {
        return Err(dsh_home_required());
    }
    let timestamp = local_timestamp();
    let mut steps = Vec::new();
    let mut manual_steps = Vec::new();

    // DSH Desktop and Pi Agent only assemble MCP for the reviewer seat; their
    // delivery seat continues to manage only its Skill and bridge/extension
    // and never touches the reviewer MCP configuration.
    let mcp_for_seat = match id {
        HarnessId::DshDesktop | HarnessId::PiAgent => seat == SeatRole::Architect,
        _ => true,
    };
    if mcp_for_seat && let Some(config_path) = config_path_for(env, id, effective_dsh.as_deref()) {
        steps.push(build_mcp_apply_step(env, id, &config_path, &timestamp)?);
    }

    let Some(skills_root) = skills_root_for(env, id, effective_dsh.as_deref()) else {
        return Err(dsh_home_required());
    };
    steps.push(build_skill_apply_step(&skills_root, seat, &timestamp)?);

    if id == HarnessId::DshDesktop && seat == SeatRole::TechLead {
        let dir = bridge_dir(env);
        steps.push(build_bridge_apply_step(env, &dir)?);
        manual_steps = dsh_apply_plan_manual_steps(env, effective_dsh.as_deref(), &dir);
    }

    if id == HarnessId::PiAgent && seat == SeatRole::TechLead {
        let dir = pi_extension_dir(env);
        steps.push(build_pi_bridge_apply_step(&dir)?);
        manual_steps = pi_apply_manual_steps(env, &dir);
    }

    if id == HarnessId::CodexCli && seat == SeatRole::TechLead {
        let dir = codex_bridge_dir(env);
        steps.push(build_codex_bridge_apply_step(&dir)?);
        manual_steps = codex_apply_manual_steps(env, &dir);
    }

    if id == HarnessId::ClaudeCode && seat == SeatRole::TechLead {
        let dir = claude_bridge_dir(env);
        steps.push(build_claude_bridge_apply_step(&dir)?);
        manual_steps = claude_apply_manual_steps(env, &dir);
    }

    let changes = steps.iter().map(|step| step.planned.clone()).collect();
    Ok(ApplyComputation {
        plan: ChangePlan {
            harness: id,
            seat: Some(seat),
            changes,
            manual_steps,
        },
        steps,
    })
}

fn compute_uninstall(
    env: &HarnessEnv,
    id: HarnessId,
    seat: Option<SeatRole>,
    dsh_home_override: Option<&Path>,
) -> Result<UninstallComputation, HarnessError> {
    let effective_dsh = env.effective_dsh_home(dsh_home_override);
    if id == HarnessId::DshDesktop && effective_dsh.is_none() {
        return Err(dsh_home_required());
    }
    let timestamp = local_timestamp();
    let mut steps = Vec::new();
    let mut manual_steps = Vec::new();

    let remove_mcp = match id {
        HarnessId::DshDesktop | HarnessId::PiAgent => seat != Some(SeatRole::TechLead),
        _ => true,
    };
    if remove_mcp
        && let Some(config_path) = config_path_for(env, id, effective_dsh.as_deref())
        && let Some(step) = build_mcp_uninstall_step(id, &config_path, &timestamp)?
    {
        steps.push(step);
    }

    if let Some(skills_root) = skills_root_for(env, id, effective_dsh.as_deref()) {
        let roles: Vec<SeatRole> = match seat {
            Some(role) => vec![role],
            None => SeatRole::ALL.to_vec(),
        };
        for role in roles {
            if let Some(step) = build_skill_uninstall_step(env, id, &skills_root, role, &timestamp)?
            {
                steps.push(step);
            }
        }
    }

    if id == HarnessId::DshDesktop && seat != Some(SeatRole::Architect) {
        manual_steps = dsh_uninstall_plan_manual_steps(env, effective_dsh.as_deref());
    }
    if id == HarnessId::PiAgent && seat != Some(SeatRole::Architect) {
        let dir = pi_extension_dir(env);
        if let Some(step) = build_pi_bridge_uninstall_step(env, &dir, &timestamp) {
            steps.push(step);
            manual_steps = pi_uninstall_manual_steps();
        }
    }
    if id == HarnessId::CodexCli && seat != Some(SeatRole::Architect) {
        let dir = codex_bridge_dir(env);
        if let Some(step) = build_codex_bridge_uninstall_step(env, &dir, &timestamp) {
            steps.push(step);
            manual_steps = codex_uninstall_manual_steps();
        }
    }
    if id == HarnessId::ClaudeCode && seat != Some(SeatRole::Architect) {
        let dir = claude_bridge_dir(env);
        if let Some(step) = build_claude_bridge_uninstall_step(env, &dir, &timestamp) {
            steps.push(step);
            manual_steps = claude_uninstall_manual_steps();
        }
    }

    let changes = steps.iter().map(|step| step.planned.clone()).collect();
    Ok(UninstallComputation {
        plan: ChangePlan {
            harness: id,
            seat,
            changes,
            manual_steps,
        },
        steps,
    })
}

fn dsh_home_required() -> HarnessError {
    HarnessError::Validation("DSH home directory is required for DSH Desktop operations".to_owned())
}

/// Manual steps after releasing the Pi Agent delivery-seat extension.
fn pi_apply_manual_steps(env: &HarnessEnv, dir: &Path) -> Vec<String> {
    let worker = dir.join("worker.mjs");
    vec![
        "已装配交付席 Skill：hub-tech-lead，并释放 pi-hub-bridge 扩展文件（Worker 入口 worker.mjs）"
            .to_owned(),
        format!(
            "启动 Pi Agent 交付席 Worker：node \"{}\" --base-url {}",
            worker.display(),
            env.hub_url
        ),
        "如 Pi Agent 已在运行，请重启以加载扩展；普通交互式 pi 会话保持静默，仅保留 /hub 查询命令"
            .to_owned(),
    ]
}

fn pi_uninstall_manual_steps() -> Vec<String> {
    vec![
        "已卸载 Pi Agent 的 pi-hub-bridge 扩展目录（已自动备份）；如交付席 Worker 正在运行，请重启或终止以停止自动领单"
            .to_owned(),
    ]
}

/// Manual steps after releasing the Codex CLI delivery-seat bridge worker.
fn codex_apply_manual_steps(env: &HarnessEnv, dir: &Path) -> Vec<String> {
    let worker = dir.join("worker.mjs");
    vec![
        "已装配交付席 Skill：hub-tech-lead，并释放 codex-hub-bridge 桥接 Worker 文件（入口 worker.mjs；不修改用户 CODEX_HOME/config.toml）"
            .to_owned(),
        format!(
            "启动 Codex CLI 交付席 Worker：node \"{}\" --base-url {}",
            worker.display(),
            env.hub_url
        ),
        "也可在 Agent Hub 执行端装配中勾选 Codex CLI 后由托管器自动拉起；桥接仅通过 -c 覆盖 approval_policy/sandbox_mode/mcp_servers.agent-hub，不传 --ignore-user-config"
            .to_owned(),
    ]
}

fn codex_uninstall_manual_steps() -> Vec<String> {
    vec![
        "已卸载 Codex CLI 的 codex-hub-bridge 桥接 Worker 目录（已自动备份）；如交付席 Worker 正在运行，请重启或终止以停止自动领单"
            .to_owned(),
    ]
}

/// Manual steps after releasing the Claude Code delivery-seat bridge worker.
fn claude_apply_manual_steps(env: &HarnessEnv, dir: &Path) -> Vec<String> {
    let worker = dir.join("worker.mjs");
    vec![
        "已装配交付席 Skill：hub-tech-lead，并释放 claude-hub-bridge 桥接 Worker 文件（入口 worker.mjs；不会改写用户 ~/.claude.json）"
            .to_owned(),
        format!(
            "启动 Claude Code 交付席 Worker：node \"{}\" --base-url {}",
            worker.display(),
            env.hub_url
        ),
        "也可在 Agent Hub 执行端装配中勾选 Claude Code 后由托管器自动拉起；桥接使用 --strict-mcp-config 与临时单包 MCP JSON 配置，默认 --permission-mode bypassPermissions，不会改写用户 ~/.claude.json"
            .to_owned(),
    ]
}

fn claude_uninstall_manual_steps() -> Vec<String> {
    vec![
        "已卸载 Claude Code 的 claude-hub-bridge 桥接 Worker 目录（已自动备份）；如交付席 Worker 正在运行，请重启或终止以停止自动领单"
            .to_owned(),
    ]
}

fn build_mcp_apply_step(
    env: &HarnessEnv,
    id: HarnessId,
    config_path: &Path,
    timestamp: &str,
) -> Result<ApplyStep, HarnessError> {
    let existing_bytes = read_existing_bytes(config_path)?;
    let existing_text = match &existing_bytes {
        Some(bytes) => Some(decode_text_required(bytes, config_path)?),
        None => None,
    };
    let cli_path = env.cli_path.to_string_lossy().into_owned();
    let upsert = match id {
        HarnessId::Antigravity => {
            let (full, preview) = upsert_json_mcp(
                existing_text.as_deref(),
                config_path,
                &cli_path,
                &env.hub_url,
                false,
                None,
            )?;
            McpUpsert {
                full,
                preview: Some(preview),
                manual_preserved: false,
            }
        }
        HarnessId::ClaudeCode => {
            let (full, preview) = upsert_json_mcp(
                existing_text.as_deref(),
                config_path,
                &cli_path,
                &env.hub_url,
                true,
                None,
            )?;
            McpUpsert {
                full,
                preview: Some(preview),
                manual_preserved: false,
            }
        }
        HarnessId::CodexCli => {
            let (full, preview) = upsert_toml_mcp(
                existing_text.as_deref(),
                config_path,
                &cli_path,
                &env.hub_url,
            )?;
            McpUpsert {
                full,
                preview: Some(preview),
                manual_preserved: false,
            }
        }
        HarnessId::DshDesktop => upsert_dsh_mcp(
            existing_text.as_deref(),
            config_path,
            &cli_path,
            &env.hub_url,
        )?,
        HarnessId::PiAgent => {
            let (full, preview) = upsert_json_mcp(
                existing_text.as_deref(),
                config_path,
                &cli_path,
                &env.hub_url,
                false,
                Some(PI_MCP_EXPOSURE),
            )?;
            McpUpsert {
                full,
                preview: Some(preview),
                manual_preserved: false,
            }
        }
    };

    let exists = existing_bytes.is_some();
    let changed = existing_text.as_deref() != Some(upsert.full.as_str());
    let action = if !exists {
        ChangeAction::Create
    } else if changed {
        ChangeAction::Update
    } else {
        ChangeAction::Unchanged
    };
    let backup = if exists && changed {
        Some(backup_base_name(config_path, timestamp))
    } else {
        None
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: config_path.to_path_buf(),
            action,
            exists,
            changed,
            backup,
            content: upsert.preview.clone(),
            summary: if upsert.manual_preserved {
                "检测到 DSH Desktop 中手动配置的 agent-hub 条目，已保留手动配置（不写入受管围栏块）"
                    .to_owned()
            } else {
                mcp_apply_summary(id, action)
            },
            files: None,
        },
        payload: ApplyPayload::WriteFile {
            target: config_path.to_path_buf(),
            full: upsert.full,
        },
    })
}

fn build_skill_apply_step(
    skills_root: &Path,
    seat: SeatRole,
    timestamp: &str,
) -> Result<ApplyStep, HarnessError> {
    let content = skill_source(seat)?;
    let target = skill_path(skills_root, seat);
    let existing = read_existing_bytes(&target)?;
    let exists = existing.is_some();
    let matches = existing
        .as_deref()
        .is_some_and(|bytes| normalize_crlf(bytes) == normalize_crlf(content.as_bytes()));
    let changed = !matches;
    let action = if !exists {
        ChangeAction::Create
    } else if matches {
        ChangeAction::Unchanged
    } else {
        ChangeAction::Update
    };
    let backup = if exists && changed {
        Some(backup_base_name(&target, timestamp))
    } else {
        None
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: target.clone(),
            action,
            exists,
            changed,
            backup,
            content: Some(content.to_owned()),
            summary: skill_apply_summary(seat, action),
            files: None,
        },
        payload: ApplyPayload::WriteSkill { target, content },
    })
}

fn build_bridge_apply_step(env: &HarnessEnv, dir: &Path) -> Result<ApplyStep, HarnessError> {
    let expected = expected_bridge_files(&env.hub_url)?;
    let released = bridge_is_released(dir, &expected)?;
    let content = render_bridge_patch(&env.hub_url)?;
    let files: Vec<String> = expected.into_iter().map(|(path, _)| path).collect();
    let action = if released {
        ChangeAction::Unchanged
    } else {
        ChangeAction::Release
    };
    let summary = if released {
        "dsh-hub-bridge 桥接插件已是最新".to_owned()
    } else {
        "释放 dsh-hub-bridge 桥接插件文件".to_owned()
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action,
            exists: dir.exists(),
            changed: !released,
            backup: None,
            content: Some(content),
            summary,
            files: Some(files),
        },
        payload: ApplyPayload::ReleaseBridge {
            dir: dir.to_path_buf(),
        },
    })
}

fn build_pi_bridge_apply_step(dir: &Path) -> Result<ApplyStep, HarnessError> {
    let expected = expected_pi_bridge_files()?;
    let released = files_match_embedded(dir, &expected)?;
    let files: Vec<String> = expected.into_iter().map(|(path, _)| path).collect();
    let action = if released {
        ChangeAction::Unchanged
    } else {
        ChangeAction::Release
    };
    let summary = if released {
        "pi-hub-bridge 扩展已是最新".to_owned()
    } else {
        "释放 pi-hub-bridge 扩展文件".to_owned()
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action,
            exists: dir.exists(),
            changed: !released,
            backup: None,
            content: None,
            summary,
            files: Some(files),
        },
        payload: ApplyPayload::ReleasePiBridge {
            dir: dir.to_path_buf(),
        },
    })
}

fn build_codex_bridge_apply_step(dir: &Path) -> Result<ApplyStep, HarnessError> {
    let expected = expected_codex_bridge_files()?;
    let released = files_match_embedded(dir, &expected)?;
    let files: Vec<String> = expected.into_iter().map(|(path, _)| path).collect();
    let action = if released {
        ChangeAction::Unchanged
    } else {
        ChangeAction::Release
    };
    let summary = if released {
        "codex-hub-bridge 桥接 Worker 已是最新".to_owned()
    } else {
        "释放 codex-hub-bridge 桥接 Worker 文件".to_owned()
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action,
            exists: dir.exists(),
            changed: !released,
            backup: None,
            content: None,
            summary,
            files: Some(files),
        },
        payload: ApplyPayload::ReleaseCodexBridge {
            dir: dir.to_path_buf(),
        },
    })
}

fn build_claude_bridge_apply_step(dir: &Path) -> Result<ApplyStep, HarnessError> {
    let expected = expected_claude_bridge_files()?;
    let released = files_match_embedded(dir, &expected)?;
    let files: Vec<String> = expected.into_iter().map(|(path, _)| path).collect();
    let action = if released {
        ChangeAction::Unchanged
    } else {
        ChangeAction::Release
    };
    let summary = if released {
        "claude-hub-bridge 桥接 Worker 已是最新".to_owned()
    } else {
        "释放 claude-hub-bridge 桥接 Worker 文件".to_owned()
    };

    Ok(ApplyStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action,
            exists: dir.exists(),
            changed: !released,
            backup: None,
            content: None,
            summary,
            files: Some(files),
        },
        payload: ApplyPayload::ReleaseClaudeBridge {
            dir: dir.to_path_buf(),
        },
    })
}

fn build_pi_bridge_uninstall_step(
    env: &HarnessEnv,
    dir: &Path,
    timestamp: &str,
) -> Option<UninstallStep> {
    if !dir.is_dir() {
        return None;
    }
    let base_name = format!("{}.bak-{timestamp}", PI_BRIDGE_DIR_NAME);
    Some(UninstallStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action: ChangeAction::Delete,
            exists: true,
            changed: true,
            backup: Some(base_name),
            content: None,
            summary: "卸载 Pi Agent 的扩展目录：pi-hub-bridge".to_owned(),
            files: None,
        },
        action: UninstallAction::RemoveSkillDir {
            dir: dir.to_path_buf(),
            backup_root: pi_extension_backup_root(env),
        },
    })
}

fn build_codex_bridge_uninstall_step(
    env: &HarnessEnv,
    dir: &Path,
    timestamp: &str,
) -> Option<UninstallStep> {
    if !dir.is_dir() {
        return None;
    }
    let base_name = format!("{}.bak-{timestamp}", CODEX_BRIDGE_DIR_NAME);
    Some(UninstallStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action: ChangeAction::Delete,
            exists: true,
            changed: true,
            backup: Some(base_name),
            content: None,
            summary: "卸载 Codex CLI 的桥接 Worker 目录：codex-hub-bridge".to_owned(),
            files: None,
        },
        action: UninstallAction::RemoveSkillDir {
            dir: dir.to_path_buf(),
            backup_root: codex_bridge_backup_root(env),
        },
    })
}

fn build_claude_bridge_uninstall_step(
    env: &HarnessEnv,
    dir: &Path,
    timestamp: &str,
) -> Option<UninstallStep> {
    if !dir.is_dir() {
        return None;
    }
    let base_name = format!("{}.bak-{timestamp}", CLAUDE_BRIDGE_DIR_NAME);
    Some(UninstallStep {
        planned: PlannedChange {
            path: dir.to_path_buf(),
            action: ChangeAction::Delete,
            exists: true,
            changed: true,
            backup: Some(base_name),
            content: None,
            summary: "卸载 Claude Code 的桥接 Worker 目录：claude-hub-bridge".to_owned(),
            files: None,
        },
        action: UninstallAction::RemoveSkillDir {
            dir: dir.to_path_buf(),
            backup_root: claude_bridge_backup_root(env),
        },
    })
}

fn build_mcp_uninstall_step(
    id: HarnessId,
    config_path: &Path,
    timestamp: &str,
) -> Result<Option<UninstallStep>, HarnessError> {
    let Some(bytes) = read_existing_bytes(config_path)? else {
        return Ok(None);
    };
    let existing = decode_text_required(&bytes, config_path)?;
    let full = match id {
        HarnessId::Antigravity | HarnessId::ClaudeCode => remove_json_mcp(&existing, config_path)?,
        HarnessId::CodexCli => remove_toml_mcp(&existing, config_path)?,
        HarnessId::DshDesktop => remove_dsh_mcp(&existing, config_path)?,
        HarnessId::PiAgent => remove_json_mcp(&existing, config_path)?,
    };
    let Some(full) = full else {
        return Ok(None);
    };
    let summary = match id {
        HarnessId::DshDesktop => "从 DSH Desktop 的受管围栏块中移除 agent-hub MCP 配置".to_owned(),
        _ => format!("从 {} 的 MCP 配置中移除 agent-hub 条目", id.label()),
    };

    Ok(Some(UninstallStep {
        planned: PlannedChange {
            path: config_path.to_path_buf(),
            action: ChangeAction::Update,
            exists: true,
            changed: true,
            backup: Some(backup_base_name(config_path, timestamp)),
            content: None,
            summary,
            files: None,
        },
        action: UninstallAction::RemoveMcp {
            target: config_path.to_path_buf(),
            full,
        },
    }))
}

fn build_skill_uninstall_step(
    env: &HarnessEnv,
    id: HarnessId,
    skills_root: &Path,
    role: SeatRole,
    timestamp: &str,
) -> Result<Option<UninstallStep>, HarnessError> {
    let dir = skills_root.join(role.skill());
    if !dir.is_dir() {
        return Ok(None);
    }
    let base_name = format!("{}.bak-{timestamp}", role.skill());
    Ok(Some(UninstallStep {
        planned: PlannedChange {
            path: dir.clone(),
            action: ChangeAction::Delete,
            exists: true,
            changed: true,
            backup: Some(base_name),
            content: None,
            summary: format!("卸载 {} 的 Skill：{}", role.label(), role.skill()),
            files: None,
        },
        action: UninstallAction::RemoveSkillDir {
            dir,
            backup_root: skill_backup_root(env, id),
        },
    }))
}

fn mcp_apply_summary(id: HarnessId, action: ChangeAction) -> String {
    match action {
        ChangeAction::Create => format!("创建 {} 的 MCP 配置并写入 agent-hub 条目", id.label()),
        ChangeAction::Update => format!("更新 {} 的 MCP 配置中的 agent-hub 条目", id.label()),
        _ => format!("{} 的 MCP 配置已是最新", id.label()),
    }
}

fn skill_apply_summary(role: SeatRole, action: ChangeAction) -> String {
    match action {
        ChangeAction::Create => format!("安装 {} 的 Skill：{}", role.label(), role.skill()),
        ChangeAction::Update => format!("更新 {} 的 Skill：{}", role.label(), role.skill()),
        _ => format!("{} 的 Skill 已是最新", role.label()),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ProfilePluginStatus {
    plugin_installed: bool,
    plugin_spec: Option<String>,
    plugin_enabled: bool,
    is_dev_link: bool,
}

fn profile_package_path(dsh_home: &Path) -> PathBuf {
    dsh_home
        .join("profiles")
        .join(DSH_PROFILE_NAME)
        .join("package.json")
}

/// Read-only parse of `<dsh_home>/profiles/desktop/package.json`.
/// A missing, non-UTF-8 or malformed file degrades to "no plugin" instead of
/// failing the probe; this function never writes the profile.
fn read_profile_plugin_status(env: &HarnessEnv, dsh_home: Option<&Path>) -> ProfilePluginStatus {
    let Some(dsh_home) = dsh_home else {
        return ProfilePluginStatus::default();
    };
    let Ok(bytes) = fs::read(profile_package_path(dsh_home)) else {
        return ProfilePluginStatus::default();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return ProfilePluginStatus::default();
    };
    let Ok(root) = serde_json::from_str::<JsonValue>(&text) else {
        return ProfilePluginStatus::default();
    };
    let Some(object) = root.as_object() else {
        return ProfilePluginStatus::default();
    };
    let (plugin_installed, plugin_spec) = match object
        .get("dependencies")
        .and_then(JsonValue::as_object)
        .and_then(|dependencies| dependencies.get(BRIDGE_PLUGIN_NAME))
    {
        Some(spec) => (true, spec.as_str().map(str::to_owned)),
        None => (false, None),
    };
    let plugin_enabled = object
        .get("dsh")
        .and_then(|value| value.get("profile"))
        .and_then(|value| value.get("bundles"))
        .and_then(JsonValue::as_array)
        .is_some_and(|bundles| {
            bundles
                .iter()
                .any(|bundle| bundle.as_str() == Some(BRIDGE_PLUGIN_NAME))
        });
    let is_dev_link = plugin_spec
        .as_deref()
        .is_some_and(|spec| is_dev_link_spec(spec, &bridge_dir(env)));
    ProfilePluginStatus {
        plugin_installed,
        plugin_spec,
        plugin_enabled,
        is_dev_link,
    }
}

/// A `link:` spec counts as a developer source link unless it points at the
/// bridge directory released by Agent Hub. The CLI's own `add link:<bridge_dir>`
/// produces the managed link and must stay uninstallable.
fn is_dev_link_spec(spec: &str, managed_bridge_dir: &Path) -> bool {
    let trimmed = spec.trim();
    let Some(target) = trimmed
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("link:"))
        .and_then(|_| trimmed.get(5..))
    else {
        return false;
    };
    let target = target.trim().trim_matches('"');
    if target.is_empty() {
        return false;
    }
    !paths_equivalent(Path::new(target), managed_bridge_dir)
}

fn paths_equivalent(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| -> String {
        let text = path.to_string_lossy().replace('/', "\\");
        let text = text.trim_end_matches('\\').to_owned();
        #[cfg(windows)]
        {
            text.to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            text
        }
    };
    normalize(left) == normalize(right)
}

fn available_dsh_cli_path(env: &HarnessEnv) -> Option<PathBuf> {
    env.dsh_cli_path.clone().filter(|path| path.is_file())
}

fn dsh_manual_install_steps(env: &HarnessEnv, bridge_dir: &Path) -> Vec<String> {
    let target = bridge_dir.to_string_lossy().replace('\\', "/");
    vec![
        format!(
            "在 DSH Desktop 中打开 Plugins → Add plugin，选择目录：{}",
            bridge_dir.display()
        ),
        format!(
            "或在 DSH 会话中调用：plugin_manager(action=\"install_bundle\", target=\"{target}\")"
        ),
        format!("安装后启用插件；Agent Hub 服务地址：{}", env.hub_url),
    ]
}

fn dsh_dev_link_apply_steps(env: &HarnessEnv, profile: &ProfilePluginStatus) -> Vec<String> {
    let spec = profile.plugin_spec.as_deref().unwrap_or("link:...");
    vec![
        format!("检测到开发态插件链接（{spec}），已保留开发态源码链接，不执行覆盖安装"),
        format!(
            "请重启 DSH Desktop 并在 Plugins 页面确认 dsh-hub-bridge 已启用；Agent Hub 服务地址：{}",
            env.hub_url
        ),
    ]
}

fn dsh_missing_cli_apply_steps(env: &HarnessEnv, bridge_dir: &Path) -> Vec<String> {
    let mut steps = dsh_manual_install_steps(env, bridge_dir);
    steps.push(
        "未找到 DSH 官方桌面 CLI（dsh.cmd）；已保留已释放的桥接文件与 Skill，请按以上步骤手动安装 dsh-hub-bridge 插件"
            .to_owned(),
    );
    steps
}

fn dsh_cli_failed_apply_steps(env: &HarnessEnv, bridge_dir: &Path, detail: &str) -> Vec<String> {
    let mut steps = vec![format!(
        "DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件失败（{detail}）；已保留已释放的桥接文件与 Skill，请按以下步骤手动安装"
    )];
    steps.extend(dsh_manual_install_steps(env, bridge_dir));
    steps
}

fn dsh_apply_plan_manual_steps(
    env: &HarnessEnv,
    effective_dsh: Option<&Path>,
    bridge_dir: &Path,
) -> Vec<String> {
    let profile = read_profile_plugin_status(env, effective_dsh);
    if profile.is_dev_link {
        return dsh_dev_link_apply_steps(env, &profile);
    }
    if let Some(cli_path) = available_dsh_cli_path(env) {
        vec![
            format!(
                "将通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件：{}",
                cli_path.display()
            ),
            format!(
                "安装后请重启 DSH Desktop 并在 Plugins 页面确认 dsh-hub-bridge 已启用；Agent Hub 服务地址：{}",
                env.hub_url
            ),
        ]
    } else {
        dsh_missing_cli_apply_steps(env, bridge_dir)
    }
}

fn apply_dsh_bridge_plugin(
    env: &HarnessEnv,
    effective_dsh: Option<&Path>,
    bridge_dir: &Path,
) -> Vec<String> {
    let profile = read_profile_plugin_status(env, effective_dsh);
    if profile.is_dev_link {
        return dsh_dev_link_apply_steps(env, &profile);
    }
    let Some(dsh_home) = effective_dsh else {
        return dsh_missing_cli_apply_steps(env, bridge_dir);
    };
    let Some(cli_path) = available_dsh_cli_path(env) else {
        return dsh_missing_cli_apply_steps(env, bridge_dir);
    };
    let link_target = format!("link:{}", bridge_dir.display());
    let args = [
        "plugin",
        "--profile",
        DSH_PROFILE_NAME,
        "add",
        link_target.as_str(),
    ];
    if let Err(detail) = run_dsh_cli(&cli_path, dsh_home, &args) {
        return dsh_cli_failed_apply_steps(env, bridge_dir, &detail);
    }
    let after = read_profile_plugin_status(env, Some(dsh_home));
    let mut steps = vec![format!(
        "已通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件：{}",
        cli_path.display()
    )];
    if after.plugin_installed && after.plugin_enabled {
        steps.push(format!(
            "已回读 profiles/{DSH_PROFILE_NAME}/package.json：插件已安装并已启用（{}）；请重启 DSH Desktop 使桥接插件生效",
            after.plugin_spec.as_deref().unwrap_or(link_target.as_str())
        ));
    } else if after.plugin_installed {
        steps.push(format!(
            "已回读 profiles/{DSH_PROFILE_NAME}/package.json：插件已安装但尚未在 dsh.profile.bundles 中启用；请重启 DSH Desktop 并在 Plugins 页面启用 dsh-hub-bridge"
        ));
    } else {
        steps.push(format!(
            "官方 CLI 已执行，但回读 profiles/{DSH_PROFILE_NAME}/package.json 未检测到 dsh-hub-bridge 插件；请重启 DSH Desktop 后检查，或按以下步骤手动安装"
        ));
        steps.extend(dsh_manual_install_steps(env, bridge_dir));
    }
    steps.push(format!("Agent Hub 服务地址：{}", env.hub_url));
    steps
}

fn dsh_dev_link_uninstall_step(profile: &ProfilePluginStatus) -> String {
    let spec = profile.plugin_spec.as_deref().unwrap_or("link:...");
    format!(
        "检测到开发态插件链接（{spec}），已保留开发态源码链接，不调用官方 CLI 卸载；如需卸载请在 DSH Desktop 的 Plugins 页面手动操作"
    )
}

fn dsh_uninstall_plan_manual_steps(env: &HarnessEnv, effective_dsh: Option<&Path>) -> Vec<String> {
    let profile = read_profile_plugin_status(env, effective_dsh);
    if profile.is_dev_link {
        vec![dsh_dev_link_uninstall_step(&profile)]
    } else if available_dsh_cli_path(env).is_some() {
        vec!["将通过 DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件".to_owned()]
    } else {
        vec![DSH_UNINSTALL_MANUAL_STEP.to_owned()]
    }
}

fn uninstall_dsh_bridge_plugin(env: &HarnessEnv, effective_dsh: Option<&Path>) -> Vec<String> {
    let profile = read_profile_plugin_status(env, effective_dsh);
    if profile.is_dev_link {
        return vec![dsh_dev_link_uninstall_step(&profile)];
    }
    let Some(dsh_home) = effective_dsh else {
        return vec![DSH_UNINSTALL_MANUAL_STEP.to_owned()];
    };
    let Some(cli_path) = available_dsh_cli_path(env) else {
        return vec![DSH_UNINSTALL_MANUAL_STEP.to_owned()];
    };
    let args = [
        "plugin",
        "--profile",
        DSH_PROFILE_NAME,
        "remove",
        BRIDGE_PLUGIN_NAME,
    ];
    match run_dsh_cli(&cli_path, dsh_home, &args) {
        Ok(()) => vec![
            format!(
                "已通过 DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件：{}",
                cli_path.display()
            ),
            "请重启 DSH Desktop 使插件卸载生效".to_owned(),
        ],
        Err(detail) => vec![
            format!("DSH 官方桌面 CLI 卸载 dsh-hub-bridge 插件失败（{detail}）"),
            DSH_UNINSTALL_MANUAL_STEP.to_owned(),
        ],
    }
}

fn run_dsh_cli(cli_path: &Path, dsh_home: &Path, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new(cli_path);
    command
        .args(args)
        .env("DSH_HOME", dsh_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|error| format!("无法启动官方 CLI {}：{error}", cli_path.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let status = output
        .status
        .code()
        .map(|code| format!("退出码 {code}"))
        .unwrap_or_else(|| "进程被终止".to_owned());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = cli_output_excerpt(stdout.trim(), stderr.trim());
    if detail.is_empty() {
        Err(status)
    } else {
        Err(format!("{status}：{detail}"))
    }
}

fn cli_output_excerpt(stdout: &str, stderr: &str) -> String {
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_owned(),
        (true, false) => stderr.to_owned(),
        (false, false) => format!("{stderr} ({stdout})"),
    };
    let normalized = combined.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() > 300 {
        let shortened: String = normalized.chars().take(300).collect();
        format!("{shortened}…")
    } else {
        normalized
    }
}

fn backup_for_planned(
    planned: &PlannedChange,
    target: &Path,
) -> Result<Option<PathBuf>, HarnessError> {
    if !planned.exists || !planned.changed {
        return Ok(None);
    }
    let base_name = planned
        .backup
        .clone()
        .unwrap_or_else(|| backup_base_name(target, &local_timestamp()));
    create_file_backup(target, &base_name).map(Some)
}

fn backup_base_name(path: &Path, timestamp: &str) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    format!("{name}.bak-{timestamp}")
}

fn create_file_backup(source: &Path, base_name: &str) -> Result<PathBuf, HarnessError> {
    let parent = source.parent().unwrap_or_else(|| Path::new("."));
    let destination = unique_backup_path(parent, base_name);
    fs::copy(source, &destination).map_err(|error| HarnessError::Io {
        path: destination.clone(),
        source: error,
    })?;
    Ok(destination)
}

fn unique_backup_path(parent: &Path, base_name: &str) -> PathBuf {
    let first = parent.join(base_name);
    if !path_taken(&first) {
        return first;
    }
    let mut suffix = 1u64;
    loop {
        let candidate = parent.join(format!("{base_name}-{suffix}"));
        if !path_taken(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn path_taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn copy_dir_recursive(source: &Path, destination: &Path) -> Result<(), HarnessError> {
    fs::create_dir_all(destination).map_err(|error| HarnessError::Io {
        path: destination.to_path_buf(),
        source: error,
    })?;
    let entries = fs::read_dir(source).map_err(|error| HarnessError::Io {
        path: source.to_path_buf(),
        source: error,
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| HarnessError::Io {
            path: source.to_path_buf(),
            source: error,
        })?;
        let file_type = entry.file_type().map_err(|error| HarnessError::Io {
            path: entry.path(),
            source: error,
        })?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|error| HarnessError::Io {
                path: to.clone(),
                source: error,
            })?;
        }
    }
    Ok(())
}

fn atomic_write_bytes(path: &Path, data: &[u8]) -> Result<(), HarnessError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|source| HarnessError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let mut temporary = None;
    for _ in 0..128 {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = path.with_file_name(format!(
            ".{file_name}.tmp-{}-{sequence}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let result = file.write_all(data).and_then(|()| file.sync_all());
                drop(file);
                if let Err(source) = result {
                    let _ = fs::remove_file(&candidate);
                    return Err(HarnessError::Io {
                        path: candidate,
                        source,
                    });
                }
                temporary = Some(candidate);
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(HarnessError::Io {
                    path: candidate,
                    source,
                });
            }
        }
    }
    let Some(temporary) = temporary else {
        return Err(HarnessError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                ErrorKind::AlreadyExists,
                "could not allocate a temporary file",
            ),
        });
    };
    if let Err(source) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(HarnessError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

fn read_existing_bytes(path: &Path) -> Result<Option<Vec<u8>>, HarnessError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(HarnessError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn decode_text_required(bytes: &[u8], path: &Path) -> Result<String, HarnessError> {
    String::from_utf8(bytes.to_vec())
        .map_err(|error| invalid_config(path, format!("file is not valid UTF-8: {error}")))
}

fn decode_text_for_probe(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec()).map_err(|error| format!("file is not valid UTF-8: {error}"))
}

fn invalid_config(path: &Path, detail: impl Into<String>) -> HarnessError {
    HarnessError::InvalidConfig {
        path: path.to_path_buf(),
        detail: detail.into(),
    }
}

fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut normalized = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            index += 1;
            continue;
        }
        normalized.push(bytes[index]);
        index += 1;
    }
    normalized
}

fn config_path_for(
    env: &HarnessEnv,
    id: HarnessId,
    effective_dsh: Option<&Path>,
) -> Option<PathBuf> {
    match id {
        HarnessId::Antigravity => Some(
            env.home_dir
                .join(".gemini")
                .join("config")
                .join("mcp_config.json"),
        ),
        HarnessId::DshDesktop => effective_dsh.map(dsh_mcp_config_path),
        HarnessId::ClaudeCode => Some(env.claude_config_path()),
        HarnessId::CodexCli => Some(env.codex_config_path()),
        HarnessId::PiAgent => Some(pi_mcp_config_path(env)),
    }
}

/// `<dsh_home>/profiles/desktop/cordis.patch.yml`: where the DSH reviewer
/// seat's managed `agent-hub-mcp` fence block lives.
fn dsh_mcp_config_path(dsh_home: &Path) -> PathBuf {
    dsh_home
        .join("profiles")
        .join(DSH_PROFILE_NAME)
        .join(BRIDGE_PATCH_FILE)
}

/// `<pi_agent_dir>/mcp.json`: where the Pi reviewer seat's `agent-hub` MCP
/// server entry lives.
fn pi_mcp_config_path(env: &HarnessEnv) -> PathBuf {
    env.pi_agent_dir.join(PI_MCP_CONFIG_FILE)
}

fn skills_root_for(
    env: &HarnessEnv,
    id: HarnessId,
    effective_dsh: Option<&Path>,
) -> Option<PathBuf> {
    match id {
        HarnessId::Antigravity => Some(env.home_dir.join(".gemini").join("config").join("skills")),
        HarnessId::DshDesktop => effective_dsh.map(|home| home.join("skills")),
        HarnessId::ClaudeCode => Some(env.claude_config_dir.join("skills")),
        HarnessId::CodexCli => Some(env.codex_home.join("skills")),
        HarnessId::PiAgent => Some(env.pi_agent_dir.join("skills")),
    }
}

fn skill_path(skills_root: &Path, role: SeatRole) -> PathBuf {
    skills_root.join(role.skill()).join("SKILL.md")
}

fn bridge_dir(env: &HarnessEnv) -> PathBuf {
    env.local_appdata.join("agent-hub").join(BRIDGE_DIR_NAME)
}

/// `<pi_agent_dir>/extensions/pi-hub-bridge`: where the Pi Coding Agent loads
/// the `pi-hub-bridge` extension from.
fn pi_extension_dir(env: &HarnessEnv) -> PathBuf {
    env.pi_agent_dir.join("extensions").join("pi-hub-bridge")
}

/// `<local_appdata>/agent-hub/codex-hub-bridge`: where the embedded Codex CLI
/// bridge worker is released.
fn codex_bridge_dir(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join(CODEX_BRIDGE_DIR_NAME)
}

/// `<local_appdata>/agent-hub/claude-hub-bridge`: where the embedded Claude Code
/// bridge worker is released.
fn claude_bridge_dir(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join(CLAUDE_BRIDGE_DIR_NAME)
}

/// Count regular files below `dir` (recursive). Missing directories count as 0.
fn count_files_recursive(dir: &Path) -> Result<usize, HarnessError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(HarnessError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    let mut files = 0usize;
    for entry in entries {
        let entry = entry.map_err(|source| HarnessError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| HarnessError::Io {
            path: entry.path(),
            source,
        })?;
        if file_type.is_dir() {
            files += count_files_recursive(&entry.path())?;
        } else if file_type.is_file() {
            files += 1;
        }
    }
    Ok(files)
}

fn skill_backup_root(env: &HarnessEnv, id: HarnessId) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join("backups")
        .join("skills")
        .join(id.as_str())
}

fn pi_extension_backup_root(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join("backups")
        .join("extensions")
        .join("pi_agent")
}

fn codex_bridge_backup_root(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join("backups")
        .join("bridges")
        .join("codex_cli")
}

fn claude_bridge_backup_root(env: &HarnessEnv) -> PathBuf {
    env.local_appdata
        .join("agent-hub")
        .join("backups")
        .join("bridges")
        .join("claude_code")
}

fn expected_bridge_files(hub_url: &str) -> Result<Vec<(String, Vec<u8>)>, HarnessError> {
    let files = bridge_files()?;
    let mut expected = Vec::with_capacity(files.len());
    for (path, data) in files {
        let bytes = if path == BRIDGE_PATCH_FILE {
            render_bridge_patch(hub_url)?.into_bytes()
        } else {
            data.into_owned()
        };
        expected.push((path, bytes));
    }
    debug_assert_eq!(expected.len(), BRIDGE_RUNTIME_FILE_COUNT);
    Ok(expected)
}

fn expected_pi_bridge_files() -> Result<Vec<(String, Vec<u8>)>, HarnessError> {
    let files = pi_bridge_files()?;
    let mut expected = Vec::with_capacity(files.len());
    for (path, data) in files {
        expected.push((path, data.into_owned()));
    }
    debug_assert_eq!(expected.len(), PI_BRIDGE_RUNTIME_FILE_COUNT);
    Ok(expected)
}

fn expected_codex_bridge_files() -> Result<Vec<(String, Vec<u8>)>, HarnessError> {
    let files = codex_bridge_files()?;
    let mut expected = Vec::with_capacity(files.len());
    for (path, data) in files {
        expected.push((path, data.into_owned()));
    }
    debug_assert_eq!(expected.len(), CODEX_BRIDGE_RUNTIME_FILE_COUNT);
    Ok(expected)
}

fn expected_claude_bridge_files() -> Result<Vec<(String, Vec<u8>)>, HarnessError> {
    let files = claude_bridge_files()?;
    let mut expected = Vec::with_capacity(files.len());
    for (path, data) in files {
        expected.push((path, data.into_owned()));
    }
    debug_assert_eq!(expected.len(), CLAUDE_BRIDGE_RUNTIME_FILE_COUNT);
    Ok(expected)
}

fn pi_extension_released(dir: &Path) -> Result<bool, HarnessError> {
    let expected = expected_pi_bridge_files()?;
    files_match_embedded(dir, &expected)
}

fn codex_bridge_released(dir: &Path) -> Result<bool, HarnessError> {
    let expected = expected_codex_bridge_files()?;
    files_match_embedded(dir, &expected)
}

fn claude_bridge_released(dir: &Path) -> Result<bool, HarnessError> {
    let expected = expected_claude_bridge_files()?;
    files_match_embedded(dir, &expected)
}

fn files_match_embedded(dir: &Path, expected: &[(String, Vec<u8>)]) -> Result<bool, HarnessError> {
    for (relative, expected_bytes) in expected {
        let path = dir.join(relative);
        match fs::read(&path) {
            Ok(actual) => {
                if actual != *expected_bytes {
                    return Ok(false);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(HarnessError::Io { path, source });
            }
        }
    }
    Ok(true)
}

fn bridge_is_released(dir: &Path, expected: &[(String, Vec<u8>)]) -> Result<bool, HarnessError> {
    for (relative, expected_bytes) in expected {
        let path = dir.join(relative);
        match fs::read(&path) {
            Ok(actual) => {
                if actual != *expected_bytes {
                    return Ok(false);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(HarnessError::Io { path, source });
            }
        }
    }
    Ok(true)
}

fn bridge_released(dir: &Path, hub_url: &str) -> Result<bool, HarnessError> {
    let expected = expected_bridge_files(hub_url)?;
    bridge_is_released(dir, &expected)
}

// ---------------------------------------------------------------------------
// DSH Desktop managed MCP fence block in `<dsh_home>/profiles/desktop/cordis.patch.yml`
// ---------------------------------------------------------------------------

/// Minimal, tolerant view of one YAML mapping item of the Cordis patch list.
/// Only the fields needed to recognize an `agent-hub` MCP server row are
/// modeled; unrelated rows and comments are ignored while scanning.
#[derive(Debug, Clone, Default)]
struct DshPatchRow {
    id: Option<String>,
    name: Option<String>,
    disabled: Option<bool>,
    enabled: Option<bool>,
    has_config: bool,
    server_name: Option<String>,
    transport: Option<String>,
    command: Option<String>,
    url: Option<String>,
    args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DshManagedRange {
    start: usize,
    end: usize,
}

/// Render the managed fence block for one DSH Desktop reviewer seat. The
/// server row is appended through `insert:` and all file paths/URLs are
/// single-quoted YAML scalars.
fn render_dsh_mcp_block(cli_path: &str, hub_url: &str) -> String {
    format!(
        "{begin}\n- insert:\n    - id: {id}\n      name: '{plugin}'\n      config:\n        serverName: agent-hub\n        transport: stdio\n        command: '{command}'\n        args:\n          - 'mcp'\n          - '--url'\n          - '{url}'\n{end}",
        begin = DSH_MCP_BEGIN_MARKER,
        id = DSH_MCP_SERVER_ID,
        plugin = DSH_MCP_SERVER_PLUGIN,
        command = yaml_single_quote(cli_path),
        url = yaml_single_quote(hub_url),
        end = DSH_MCP_END_MARKER,
    )
}

fn yaml_single_quote(value: &str) -> String {
    value.replace('\'', "''")
}

/// Locate the managed fence block by its exact marker lines. Missing markers
/// are `None`; unmatched or duplicated markers are configuration errors so
/// apply/uninstall never corrupt an ambiguous file.
fn dsh_managed_block_range(text: &str) -> Result<Option<DshManagedRange>, String> {
    let mut start = None;
    let mut end = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let content = line.trim_end_matches(['\r', '\n']);
        let trimmed = content.trim();
        if trimmed == DSH_MCP_BEGIN_MARKER {
            if start.is_some() {
                return Err("duplicate managed agent-hub-mcp fence block".to_owned());
            }
            if end.is_some() {
                return Err(
                    "managed agent-hub-mcp end marker appears before begin marker".to_owned(),
                );
            }
            start = Some(line_start);
        } else if trimmed == DSH_MCP_END_MARKER {
            if start.is_none() || end.is_some() {
                return Err("unmatched managed agent-hub-mcp end marker".to_owned());
            }
            end = Some(offset);
        }
    }
    match (start, end) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) => Ok(Some(DshManagedRange { start, end })),
        (Some(_), None) => Err("unterminated managed agent-hub-mcp fence block".to_owned()),
        (None, Some(_)) => Err("unmatched managed agent-hub-mcp end marker".to_owned()),
    }
}

fn strip_dsh_managed_range(text: &str, range: DshManagedRange) -> String {
    let mut outside = String::with_capacity(text.len() - (range.end - range.start));
    outside.push_str(&text[..range.start]);
    outside.push_str(&text[range.end..]);
    outside
}

fn upsert_dsh_mcp(
    existing: Option<&str>,
    path: &Path,
    cli_path: &str,
    hub_url: &str,
) -> Result<McpUpsert, HarnessError> {
    let block = render_dsh_mcp_block(cli_path, hub_url);
    let text = existing.unwrap_or("");
    let range = dsh_managed_block_range(text).map_err(|detail| invalid_config(path, detail))?;
    if range.is_none() {
        let outside_rows = parse_dsh_patch_rows(text);
        if outside_rows.iter().any(dsh_row_is_agent_hub_server) {
            // A manually added DSH UI connector row already owns the
            // `agent-hub` server name; never insert a colliding block and
            // never rewrite the user-managed row.
            return Ok(McpUpsert {
                full: text.to_owned(),
                preview: None,
                manual_preserved: true,
            });
        }
    }
    let full = match range {
        Some(range) => {
            let mut updated = String::with_capacity(text.len() + block.len());
            updated.push_str(&text[..range.start]);
            updated.push_str(&block);
            updated.push('\n');
            updated.push_str(&text[range.end..]);
            updated
        }
        None => {
            let mut updated = String::with_capacity(text.len() + block.len() + 2);
            updated.push_str(text);
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(&block);
            updated.push('\n');
            updated
        }
    };
    Ok(McpUpsert {
        full,
        preview: Some(block),
        manual_preserved: false,
    })
}

fn remove_dsh_mcp(existing: &str, path: &Path) -> Result<Option<String>, HarnessError> {
    let Some(range) =
        dsh_managed_block_range(existing).map_err(|detail| invalid_config(path, detail))?
    else {
        // Only the managed fence block is owned by Agent Hub; manually added
        // rows stay untouched on uninstall.
        return Ok(None);
    };
    Ok(Some(strip_dsh_managed_range(existing, range)))
}

fn parse_dsh_mcp_probe(text: &str, hub_url: &str) -> Result<McpStatus, String> {
    let range = dsh_managed_block_range(text)?;
    let (managed_entry, outside_text) = match range {
        Some(range) => {
            let managed_block = &text[range.start..range.end];
            let entries: Vec<DshPatchRow> = parse_dsh_patch_rows(managed_block)
                .into_iter()
                .filter(dsh_row_is_agent_hub_server)
                .collect();
            if entries.len() > 1 {
                return Err(
                    "managed agent-hub-mcp fence block declares multiple agent-hub rows".to_owned(),
                );
            }
            let Some(entry) = entries.into_iter().next() else {
                return Err(
                    "managed agent-hub-mcp fence block does not declare an agent-hub server row"
                        .to_owned(),
                );
            };
            (Some(entry), strip_dsh_managed_range(text, range))
        }
        None => (None, text.to_owned()),
    };
    let outside_rows = parse_dsh_patch_rows(&outside_text);
    let (entry, override_disabled) = match managed_entry {
        Some(entry) => {
            let target_id = entry
                .id
                .clone()
                .unwrap_or_else(|| DSH_MCP_SERVER_ID.to_owned());
            let override_disabled = dsh_disabled_override(&outside_rows, &target_id);
            (entry, override_disabled)
        }
        None => {
            let Some(entry) = outside_rows
                .iter()
                .find(|row| dsh_row_is_agent_hub_server(row))
                .cloned()
            else {
                return Ok(McpStatus::not_configured());
            };
            let target_id = entry
                .id
                .clone()
                .unwrap_or_else(|| DSH_MCP_SERVER_ID.to_owned());
            let override_disabled = dsh_disabled_override(&outside_rows, &target_id);
            (entry, override_disabled)
        }
    };
    if override_disabled || entry.disabled == Some(true) || entry.enabled == Some(false) {
        return Ok(McpStatus::not_configured());
    }
    let configured_url = dsh_args_url(&entry.args).or_else(|| entry.url.clone());
    Ok(McpStatus {
        configured: true,
        configured_url: configured_url.clone(),
        url_mismatch: configured_url.as_deref() != Some(hub_url),
        configured_command: entry.command,
    })
}

fn dsh_row_is_agent_hub_server(row: &DshPatchRow) -> bool {
    if !row.has_config {
        return false;
    }
    if row.server_name.as_deref() == Some(MCP_SERVER_KEY) {
        return true;
    }
    row.id.as_deref() == Some(DSH_MCP_SERVER_ID)
        && row.name.as_deref().is_some_and(|name| {
            name == DSH_MCP_SERVER_PLUGIN || name == "@deepseek-ai/dsh-mcp-client"
        })
}

fn dsh_disabled_override(rows: &[DshPatchRow], target_id: &str) -> bool {
    let mut disabled = false;
    for row in rows {
        if row.id.as_deref() == Some(target_id)
            && !row.has_config
            && row.server_name.is_none()
            && let Some(value) = row.disabled
        {
            disabled = value;
        }
    }
    disabled
}

fn dsh_args_url(args: &[String]) -> Option<String> {
    let mut iterator = args.iter();
    while let Some(value) = iterator.next() {
        if value == "--url" {
            return iterator.next().cloned();
        }
    }
    None
}

fn leading_spaces(line: &str) -> usize {
    line.chars()
        .take_while(|character| *character == ' ')
        .count()
}

/// Strip a YAML comment marker outside single/double quoted scalars.
fn strip_yaml_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    let mut single = false;
    let mut double = false;
    let mut escaped = false;
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if single {
            if byte == b'\'' {
                if bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                    continue;
                }
                single = false;
            }
        } else if double {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                double = false;
            }
        } else {
            match byte {
                b'\'' => single = true,
                b'"' => double = true,
                b'#' if index == 0 || matches!(bytes[index - 1], b' ' | b'\t') => {
                    return &raw[..index];
                }
                _ => {}
            }
        }
        index += 1;
    }
    raw
}

fn split_yaml_key(content: &str) -> Option<(&str, &str)> {
    let trimmed = content.trim_start();
    let bytes = trimmed.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b':' {
            let next = bytes.get(index + 1).copied();
            if next.is_none() || matches!(next, Some(b' ' | b'\t')) {
                let key = trimmed[..index].trim();
                if !key.is_empty()
                    && !key.chars().any(char::is_whitespace)
                    && !key.starts_with(['\'', '"', '[', '{', '-'])
                {
                    return Some((key, trimmed[index + 1..].trim()));
                }
            }
            return None;
        }
        if matches!(byte, b' ' | b'\t' | b'#' | b'\'' | b'"' | b'[' | b'{') {
            return None;
        }
        index += 1;
    }
    None
}

fn yaml_unquote_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut output = String::with_capacity(inner.len());
        let mut characters = inner.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                match characters.next() {
                    Some('n') => output.push('\n'),
                    Some('t') => output.push('\t'),
                    Some('r') => output.push('\r'),
                    Some('\\') => output.push('\\'),
                    Some('"') => output.push('"'),
                    Some('/') => output.push('/'),
                    Some(other) => {
                        output.push('\\');
                        output.push(other);
                    }
                    None => output.push('\\'),
                }
            } else {
                output.push(character);
            }
        }
        return output;
    }
    trimmed.to_owned()
}

fn parse_yaml_bool(raw: &str) -> Option<bool> {
    match raw.trim() {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn parse_yaml_flow_list(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut items = Vec::new();
    let mut current = String::new();
    let mut single = false;
    let mut double = false;
    let mut escaped = false;
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        if single {
            current.push(character);
            if character == '\'' {
                if characters.peek() == Some(&'\'') {
                    current.push(characters.next().unwrap_or('\''));
                } else {
                    single = false;
                }
            }
        } else if double {
            current.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                double = false;
            }
        } else {
            match character {
                '\'' => {
                    single = true;
                    current.push(character);
                }
                '"' => {
                    double = true;
                    current.push(character);
                }
                ',' => {
                    let item = current.trim();
                    if !item.is_empty() {
                        items.push(yaml_unquote_scalar(item));
                    }
                    current.clear();
                }
                _ => current.push(character),
            }
        }
    }
    let item = current.trim();
    if !item.is_empty() {
        items.push(yaml_unquote_scalar(item));
    }
    Some(items)
}

fn parse_dsh_config_children(children: &[&str], row: &mut DshPatchRow) {
    let cleaned: Vec<(usize, &str)> = children
        .iter()
        .filter_map(|raw| {
            let without_comment = strip_yaml_comment(raw);
            let content = without_comment.trim();
            if content.is_empty() {
                None
            } else {
                Some((leading_spaces(without_comment), content))
            }
        })
        .collect();
    if cleaned.is_empty() {
        return;
    }
    let base = cleaned[0].0;
    let mut index = 0usize;
    while index < cleaned.len() {
        let (indent, content) = cleaned[index];
        if indent != base {
            index += 1;
            continue;
        }
        let Some((key, value)) = split_yaml_key(content) else {
            index += 1;
            continue;
        };
        let value = value.trim();
        match key {
            "serverName" => row.server_name = Some(yaml_unquote_scalar(value)),
            "transport" => row.transport = Some(yaml_unquote_scalar(value)),
            "command" => row.command = Some(yaml_unquote_scalar(value)),
            "url" => row.url = Some(yaml_unquote_scalar(value)),
            "enabled" => row.enabled = parse_yaml_bool(value),
            "disabled" => row.disabled = parse_yaml_bool(value),
            "args" => {
                if value.is_empty() {
                    let args_indent = indent;
                    let mut item_index = index + 1;
                    while item_index < cleaned.len() && cleaned[item_index].0 > args_indent {
                        let (_, item_content) = cleaned[item_index];
                        if let Some(item) = item_content.strip_prefix("- ") {
                            let item = item.trim();
                            if !item.is_empty() {
                                row.args.push(yaml_unquote_scalar(item));
                            }
                        }
                        item_index += 1;
                    }
                } else if let Some(items) = parse_yaml_flow_list(value) {
                    row.args = items;
                } else {
                    row.args = vec![yaml_unquote_scalar(value)];
                }
            }
            _ => {}
        }
        index += 1;
    }
}

fn parse_dsh_patch_rows(text: &str) -> Vec<DshPatchRow> {
    let lines: Vec<&str> = text.lines().collect();
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        let raw = lines[index];
        let without_comment = strip_yaml_comment(raw);
        let trimmed_start = without_comment.trim_start();
        let Some(rest) = trimmed_start.strip_prefix("- ") else {
            index += 1;
            continue;
        };
        let after = rest.trim_start();
        let Some((first_key, first_value)) = split_yaml_key(after) else {
            index += 1;
            continue;
        };
        if first_key == "insert"
            || !matches!(first_key, "id" | "name" | "disabled" | "enabled" | "config")
        {
            index += 1;
            continue;
        }
        let indent = leading_spaces(raw);
        let key_col = indent + 2 + (rest.len() - after.len());
        let mut end = index + 1;
        while end < lines.len() {
            let candidate = strip_yaml_comment(lines[end]);
            if candidate.trim().is_empty() {
                end += 1;
                continue;
            }
            let candidate_indent = leading_spaces(candidate);
            if candidate_indent < key_col {
                break;
            }
            end += 1;
        }

        struct OwnEntry {
            key: String,
            value: String,
            line_index: usize,
        }
        let mut entries = vec![OwnEntry {
            key: first_key.to_owned(),
            value: first_value.to_owned(),
            line_index: index,
        }];
        let mut cursor = index + 1;
        while cursor < end {
            let candidate = strip_yaml_comment(lines[cursor]);
            if candidate.trim().is_empty() {
                cursor += 1;
                continue;
            }
            if leading_spaces(candidate) == key_col {
                let content = candidate.trim_start();
                if !content.starts_with("- ")
                    && let Some((key, value)) = split_yaml_key(content)
                {
                    entries.push(OwnEntry {
                        key: key.to_owned(),
                        value: value.to_owned(),
                        line_index: cursor,
                    });
                }
            }
            cursor += 1;
        }

        let mut row = DshPatchRow::default();
        for (position, entry) in entries.iter().enumerate() {
            let child_start = entry.line_index + 1;
            let child_end = entries
                .get(position + 1)
                .map(|next| next.line_index)
                .unwrap_or(end);
            let value = entry.value.trim();
            match entry.key.as_str() {
                "id" => row.id = Some(yaml_unquote_scalar(strip_yaml_comment(value))),
                "name" => row.name = Some(yaml_unquote_scalar(strip_yaml_comment(value))),
                "disabled" => row.disabled = parse_yaml_bool(strip_yaml_comment(value)),
                "enabled" => row.enabled = parse_yaml_bool(strip_yaml_comment(value)),
                "config" => {
                    row.has_config = true;
                    if value.is_empty() {
                        let children = &lines[child_start..child_end];
                        parse_dsh_config_children(children, &mut row);
                    }
                }
                _ => {}
            }
        }
        rows.push(row);
        index = end;
    }
    rows
}

/// Parse the top-level JSON of an MCP config file. A zero-byte or
/// whitespace-only file is an empty configuration and maps to `{}` so a fresh
/// placeholder file does not block probe/apply/uninstall. Any non-empty
/// content must still be valid JSON; callers validate the root shape.
fn parse_json_config_root(content: &str) -> Result<JsonValue, serde_json::Error> {
    if content.trim().is_empty() {
        Ok(JsonValue::Object(Map::new()))
    } else {
        serde_json::from_str(content)
    }
}

fn parse_json_probe(content: &str, hub_url: &str) -> Result<McpStatus, String> {
    let root: JsonValue =
        parse_json_config_root(content).map_err(|error| format!("invalid JSON: {error}"))?;
    let Some(object) = root.as_object() else {
        return Err("top-level JSON value must be an object".to_owned());
    };
    let Some(servers_value) = object.get("mcpServers") else {
        return Ok(McpStatus::not_configured());
    };
    if servers_value.is_null() {
        return Ok(McpStatus::not_configured());
    }
    let Some(servers) = servers_value.as_object() else {
        return Err("mcpServers must be an object".to_owned());
    };
    let Some(entry_value) = servers.get(MCP_SERVER_KEY) else {
        return Ok(McpStatus::not_configured());
    };
    let Some(entry) = entry_value.as_object() else {
        return Ok(McpStatus::not_configured());
    };
    let command = entry
        .get("command")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let configured_url = json_args_url(entry.get("args"));
    Ok(McpStatus {
        configured: true,
        configured_url: configured_url.clone(),
        url_mismatch: configured_url.as_deref() != Some(hub_url),
        configured_command: command,
    })
}

fn json_args_url(args_value: Option<&JsonValue>) -> Option<String> {
    let args = args_value?.as_array()?;
    let position = args
        .iter()
        .position(|value| value.as_str() == Some("--url"))?;
    args.get(position + 1)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn parse_toml_probe(content: &str, hub_url: &str) -> Result<McpStatus, String> {
    let document: DocumentMut = content
        .parse()
        .map_err(|error| format!("invalid TOML: {error}"))?;
    let root = document.as_table();
    let Some(servers_item) = root.get("mcp_servers") else {
        return Ok(McpStatus::not_configured());
    };
    if servers_item.is_none() {
        return Ok(McpStatus::not_configured());
    }
    let Some(servers) = servers_item.as_table() else {
        return Err("mcp_servers must be a table".to_owned());
    };
    let Some(entry_item) = servers.get(MCP_SERVER_KEY) else {
        return Ok(McpStatus::not_configured());
    };
    if entry_item.is_none() {
        return Ok(McpStatus::not_configured());
    }
    let Some(entry) = entry_item.as_table_like() else {
        return Ok(McpStatus::not_configured());
    };
    let command = entry
        .get("command")
        .and_then(|item| item.as_str())
        .map(str::to_owned);
    let configured_url = entry.get("args").and_then(toml_args_url);
    Ok(McpStatus {
        configured: true,
        configured_url: configured_url.clone(),
        url_mismatch: configured_url.as_deref() != Some(hub_url),
        configured_command: command,
    })
}

fn toml_args_url(item: &Item) -> Option<String> {
    let array = item.as_array()?;
    let mut iterator = array.iter();
    while let Some(value) = iterator.next() {
        if value.as_str() == Some("--url") {
            return iterator
                .next()
                .and_then(|next| next.as_str())
                .map(str::to_owned);
        }
    }
    None
}

fn upsert_json_mcp(
    existing: Option<&str>,
    path: &Path,
    cli_path: &str,
    hub_url: &str,
    with_type: bool,
    exposure: Option<&str>,
) -> Result<(String, String), HarnessError> {
    let mut root: JsonValue = match existing {
        Some(text) => parse_json_config_root(text)
            .map_err(|error| invalid_config(path, format!("invalid JSON: {error}")))?,
        None => JsonValue::Object(Map::new()),
    };
    let root_object = root
        .as_object_mut()
        .ok_or_else(|| invalid_config(path, "top-level JSON value must be an object"))?;
    if !root_object.contains_key("mcpServers")
        || root_object
            .get("mcpServers")
            .is_some_and(JsonValue::is_null)
    {
        root_object.insert("mcpServers".to_owned(), JsonValue::Object(Map::new()));
    } else if !root_object
        .get("mcpServers")
        .is_some_and(JsonValue::is_object)
    {
        return Err(invalid_config(path, "mcpServers must be an object"));
    }
    let servers = root_object
        .get_mut("mcpServers")
        .and_then(JsonValue::as_object_mut)
        .ok_or_else(|| invalid_config(path, "mcpServers must be an object"))?;

    let mut entry = match servers.get(MCP_SERVER_KEY).and_then(JsonValue::as_object) {
        Some(existing_entry) => existing_entry.clone(),
        None => Map::new(),
    };
    if with_type {
        if entry.get("type").and_then(JsonValue::as_str) != Some("stdio") {
            entry.insert("type".to_owned(), JsonValue::String("stdio".to_owned()));
        }
    } else if exposure.is_some()
        && entry.contains_key("type")
        && entry.get("type").and_then(JsonValue::as_str) != Some("stdio")
    {
        // Pi Agent accepts an optional `type`; a stale non-stdio type would
        // contradict the stdio command we write, so normalize it.
        entry.insert("type".to_owned(), JsonValue::String("stdio".to_owned()));
    }
    entry.insert("command".to_owned(), JsonValue::String(cli_path.to_owned()));
    entry.insert(
        "args".to_owned(),
        JsonValue::Array(vec![
            JsonValue::String("mcp".to_owned()),
            JsonValue::String("--url".to_owned()),
            JsonValue::String(hub_url.to_owned()),
        ]),
    );
    if let Some(exposure) = exposure {
        entry.insert(
            "exposure".to_owned(),
            JsonValue::String(exposure.to_owned()),
        );
    }
    let entry_value = JsonValue::Object(entry);
    let preview = serde_json::to_string_pretty(&entry_value)
        .map_err(|error| invalid_config(path, format!("cannot serialize JSON: {error}")))?;
    servers.insert(MCP_SERVER_KEY.to_owned(), entry_value);
    let full = format!(
        "{}\n",
        serde_json::to_string_pretty(&root)
            .map_err(|error| invalid_config(path, format!("cannot serialize JSON: {error}")))?
    );
    Ok((full, preview))
}

fn remove_json_mcp(existing: &str, path: &Path) -> Result<Option<String>, HarnessError> {
    let mut root: JsonValue = parse_json_config_root(existing)
        .map_err(|error| invalid_config(path, format!("invalid JSON: {error}")))?;
    let root_object = root
        .as_object_mut()
        .ok_or_else(|| invalid_config(path, "top-level JSON value must be an object"))?;
    let Some(servers_value) = root_object.get_mut("mcpServers") else {
        return Ok(None);
    };
    if servers_value.is_null() {
        return Ok(None);
    }
    let Some(servers) = servers_value.as_object_mut() else {
        return Err(invalid_config(path, "mcpServers must be an object"));
    };
    if servers.remove(MCP_SERVER_KEY).is_none() {
        return Ok(None);
    }
    let full = format!(
        "{}\n",
        serde_json::to_string_pretty(&root)
            .map_err(|error| invalid_config(path, format!("cannot serialize JSON: {error}")))?
    );
    Ok(Some(full))
}

fn upsert_toml_mcp(
    existing: Option<&str>,
    path: &Path,
    cli_path: &str,
    hub_url: &str,
) -> Result<(String, String), HarnessError> {
    let mut document: DocumentMut = match existing {
        Some(text) => text
            .parse()
            .map_err(|error| invalid_config(path, format!("invalid TOML: {error}")))?,
        None => DocumentMut::new(),
    };
    let needs_leading_newline =
        existing.is_some_and(|text| !text.is_empty() && !text.ends_with('\n'));
    let entry_leading = if needs_leading_newline { "\n" } else { "" };

    {
        let root = document.as_table_mut();
        if !root.contains_key("mcp_servers") {
            let mut servers = Table::new();
            servers.set_implicit(true);
            root.insert("mcp_servers", Item::Table(servers));
        }
        let servers = match root.get_mut("mcp_servers") {
            Some(Item::Table(table)) => table,
            Some(_) => return Err(invalid_config(path, "mcp_servers must be a table")),
            None => unreachable!("mcp_servers was inserted above"),
        };
        match servers.get_mut(MCP_SERVER_KEY) {
            Some(Item::Table(table)) => {
                set_toml_string(table, "command", cli_path);
                set_toml_args(table, hub_url);
            }
            Some(Item::Value(TomlValue::InlineTable(inline))) => {
                set_inline_string(inline, "command", cli_path);
                set_inline_args(inline, hub_url);
            }
            _ => {
                let mut table = Table::new();
                set_toml_string(&mut table, "command", cli_path);
                set_toml_args(&mut table, hub_url);
                table.decor_mut().set_prefix(entry_leading);
                // Append after every existing table while keeping the rest of
                // the document byte-for-byte untouched.
                table.set_position(Some(isize::MAX));
                servers.insert(MCP_SERVER_KEY, Item::Table(table));
            }
        }
    }

    let mut full = document.to_string();
    if !full.ends_with('\n') {
        full.push('\n');
    }
    let preview = toml_entry_preview(cli_path, hub_url)?;
    Ok((full, preview))
}

fn toml_entry_preview(cli_path: &str, hub_url: &str) -> Result<String, HarnessError> {
    let mut document = DocumentMut::new();
    let mut servers = Table::new();
    servers.set_implicit(true);
    let mut entry = Table::new();
    set_toml_string(&mut entry, "command", cli_path);
    set_toml_args(&mut entry, hub_url);
    servers.insert(MCP_SERVER_KEY, Item::Table(entry));
    document
        .as_table_mut()
        .insert("mcp_servers", Item::Table(servers));
    let mut preview = document.to_string();
    while preview.ends_with('\n') || preview.ends_with('\r') {
        preview.pop();
    }
    Ok(preview)
}

fn set_toml_string(table: &mut Table, key: &str, text: &str) {
    let decor = table
        .get(key)
        .and_then(Item::as_value)
        .map(|value| value.decor().clone());
    let mut value = TomlValue::from(text);
    if let Some(decor) = decor {
        *value.decor_mut() = decor;
    }
    match table.get_mut(key) {
        Some(item) => *item = Item::Value(value),
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

fn set_toml_args(table: &mut Table, hub_url: &str) {
    let decor = table
        .get("args")
        .and_then(Item::as_value)
        .map(|value| value.decor().clone());
    let mut value = toml_args_value(hub_url);
    if let Some(decor) = decor {
        *value.decor_mut() = decor;
    }
    match table.get_mut("args") {
        Some(item) => *item = Item::Value(value),
        None => {
            table.insert("args", Item::Value(value));
        }
    }
}

fn toml_args_value(hub_url: &str) -> TomlValue {
    let mut array = Array::new();
    array.push("mcp");
    array.push("--url");
    array.push(hub_url);
    TomlValue::Array(array)
}

fn set_inline_string(inline: &mut InlineTable, key: &str, text: &str) {
    let decor = inline.get(key).map(|value| value.decor().clone());
    let mut value = TomlValue::from(text);
    if let Some(decor) = decor {
        *value.decor_mut() = decor;
    }
    inline.insert(key, value);
}

fn set_inline_args(inline: &mut InlineTable, hub_url: &str) {
    let decor = inline.get("args").map(|value| value.decor().clone());
    let mut value = toml_args_value(hub_url);
    if let Some(decor) = decor {
        *value.decor_mut() = decor;
    }
    inline.insert("args", value);
}

fn remove_toml_mcp(existing: &str, path: &Path) -> Result<Option<String>, HarnessError> {
    let mut document: DocumentMut = existing
        .parse()
        .map_err(|error| invalid_config(path, format!("invalid TOML: {error}")))?;
    let remove_parent;
    {
        let root = document.as_table_mut();
        let Some(servers_item) = root.get_mut("mcp_servers") else {
            return Ok(None);
        };
        if servers_item.is_none() {
            return Ok(None);
        }
        let Some(servers) = servers_item.as_table_mut() else {
            return Err(invalid_config(path, "mcp_servers must be a table"));
        };
        if !servers.contains_key(MCP_SERVER_KEY) {
            return Ok(None);
        }
        servers.remove(MCP_SERVER_KEY);
        remove_parent = servers.is_empty() && servers.is_implicit();
    }
    if remove_parent {
        document.as_table_mut().remove("mcp_servers");
    }
    let mut full = document.to_string();
    if !full.is_empty() && !full.ends_with('\n') {
        full.push('\n');
    }
    Ok(Some(full))
}
