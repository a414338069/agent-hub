use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::HubError;

/// Filesystem location used when `serve --config` is omitted.
pub const CONFIG_PATH_ENV: &str = "AGENT_HUB_CONFIG";

/// Canonical field names accepted by config files, environment variables and
/// the `serve` CLI overrides.
pub const FIELD_NAMES: [&str; 9] = [
    "max_concurrency",
    "max_review_rounds",
    "max_gate_retries",
    "max_conflict_retries",
    "max_architect_interventions",
    "handoff_token_threshold",
    "handoff_round_threshold",
    "stall_timeout_minutes",
    "architect_rotate_hint_rounds",
];

/// Environment variable names for the thresholds. Every variable uses
/// the `AGENT_HUB_` prefix plus the upper-case [`FIELD_NAMES`] entry.
pub const ENV_NAMES: [(&str, &str); 9] = [
    ("AGENT_HUB_MAX_CONCURRENCY", "max_concurrency"),
    ("AGENT_HUB_MAX_REVIEW_ROUNDS", "max_review_rounds"),
    ("AGENT_HUB_MAX_GATE_RETRIES", "max_gate_retries"),
    ("AGENT_HUB_MAX_CONFLICT_RETRIES", "max_conflict_retries"),
    (
        "AGENT_HUB_MAX_ARCHITECT_INTERVENTIONS",
        "max_architect_interventions",
    ),
    (
        "AGENT_HUB_HANDOFF_TOKEN_THRESHOLD",
        "handoff_token_threshold",
    ),
    (
        "AGENT_HUB_HANDOFF_ROUND_THRESHOLD",
        "handoff_round_threshold",
    ),
    ("AGENT_HUB_STALL_TIMEOUT_MINUTES", "stall_timeout_minutes"),
    (
        "AGENT_HUB_ARCHITECT_ROTATE_HINT_ROUNDS",
        "architect_rotate_hint_rounds",
    ),
];

/// Runtime thresholds from SPEC §5.
///
/// All defaults are intentionally defined in one place so the config
/// file, environment variables, CLI and HTTP layer share the same values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HubConfig {
    pub max_concurrency: u32,
    pub max_review_rounds: u32,
    pub max_gate_retries: u32,
    pub max_conflict_retries: u32,
    /// Maximum number of technical decisions the architect seat may resolve
    /// for one work package before further technical blockers go to the owner.
    pub max_architect_interventions: u32,
    pub handoff_token_threshold: u64,
    pub handoff_round_threshold: u32,
    pub stall_timeout_minutes: u64,
    pub architect_rotate_hint_rounds: u32,
}

/// Optional per-field overrides supplied by `serve` CLI flags. Unset fields
/// fall through to the environment and then the config file / defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigOverrides {
    pub max_concurrency: Option<u32>,
    pub max_review_rounds: Option<u32>,
    pub max_gate_retries: Option<u32>,
    pub max_conflict_retries: Option<u32>,
    pub max_architect_interventions: Option<u32>,
    pub handoff_token_threshold: Option<u64>,
    pub handoff_round_threshold: Option<u32>,
    pub stall_timeout_minutes: Option<u64>,
    pub architect_rotate_hint_rounds: Option<u32>,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 3,
            max_review_rounds: 3,
            max_gate_retries: 3,
            max_conflict_retries: 3,
            max_architect_interventions: 2,
            handoff_token_threshold: 400_000,
            handoff_round_threshold: 3,
            stall_timeout_minutes: 25,
            architect_rotate_hint_rounds: 10,
        }
    }
}

impl HubConfig {
    /// Resolve the effective config with the precedence
    /// `CLI overrides > environment variables > config file > defaults`.
    ///
    /// `cli_path` is the `--config` flag; when omitted,
    /// [`CONFIG_PATH_ENV`] (`AGENT_HUB_CONFIG`) is consulted. TOML is the
    /// default format; a `.json` extension selects a flat JSON object. Files
    /// contain only the fields being overridden; unknown fields and invalid
    /// values are rejected rather than silently ignored. The merged result is
    /// validated before it can be used to open the server.
    pub fn resolve(
        cli_path: Option<&Path>,
        env: impl Fn(&str) -> Option<String>,
        overrides: &ConfigOverrides,
    ) -> Result<Self, HubError> {
        let path = match cli_path {
            Some(path) => Some(path.to_path_buf()),
            None => match env(CONFIG_PATH_ENV) {
                Some(value) if !value.trim().is_empty() => Some(PathBuf::from(value.trim())),
                _ => None,
            },
        };
        let mut config = match path {
            Some(path) => Self::from_file(&path)?,
            None => Self::default(),
        };
        config.apply_env(env)?;
        config.apply_overrides(overrides);
        config.validate()?;
        Ok(config)
    }

    /// Read a flat config file. Files ending in `.json` are parsed as a JSON
    /// object; every other extension is parsed as TOML.
    pub fn from_file(path: &Path) -> Result<Self, HubError> {
        let text = std::fs::read_to_string(path).map_err(|error| {
            HubError::Validation(format!(
                "cannot read config file {}: {error}",
                path.display()
            ))
        })?;
        let is_json = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        if is_json {
            Self::from_json_str(&text)
        } else {
            Self::from_toml_str(&text)
        }
    }

    /// Parse a flat TOML table such as `max_concurrency = 4`.
    pub fn from_toml_str(text: &str) -> Result<Self, HubError> {
        let document: toml_edit::DocumentMut = text
            .parse()
            .map_err(|error| HubError::Validation(format!("invalid TOML config: {error}")))?;
        let mut config = Self::default();
        for (key, item) in document.iter() {
            ensure_known_field(key)?;
            let value = item.as_integer().ok_or_else(|| {
                HubError::Validation(format!("config field {key:?} must be an integer"))
            })?;
            let value = u64::try_from(value).map_err(|_| {
                HubError::Validation(format!("config field {key:?} must be a positive integer"))
            })?;
            config.assign(key, value)?;
        }
        Ok(config)
    }

    /// Parse a flat JSON object with the same field names as [`HubConfig`].
    pub fn from_json_str(text: &str) -> Result<Self, HubError> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| HubError::Validation(format!("invalid JSON config: {error}")))?;
        let object = value
            .as_object()
            .ok_or_else(|| HubError::Validation("JSON config must be an object".into()))?;
        let mut config = Self::default();
        for (key, value) in object {
            ensure_known_field(key)?;
            let value = value.as_u64().ok_or_else(|| {
                HubError::Validation(format!(
                    "config field {key:?} must be a non-negative integer"
                ))
            })?;
            config.assign(key, value)?;
        }
        Ok(config)
    }

    /// Apply `AGENT_HUB_*` environment variables. The caller supplies the
    /// lookup closure so tests never need to mutate process-wide state.
    pub fn apply_env(&mut self, env: impl Fn(&str) -> Option<String>) -> Result<(), HubError> {
        for (env_name, field) in ENV_NAMES {
            let Some(raw) = env(env_name) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(HubError::Validation(format!(
                    "{env_name} must be a positive integer, got an empty value"
                )));
            }
            let value: u64 = trimmed.parse().map_err(|_| {
                HubError::Validation(format!(
                    "{env_name} must be a positive integer, got {raw:?}"
                ))
            })?;
            self.assign(field, value)?;
        }
        Ok(())
    }

    /// Apply explicitly provided CLI values last so they win over every other
    /// source.
    pub fn apply_overrides(&mut self, overrides: &ConfigOverrides) {
        if let Some(value) = overrides.max_concurrency {
            self.max_concurrency = value;
        }
        if let Some(value) = overrides.max_review_rounds {
            self.max_review_rounds = value;
        }
        if let Some(value) = overrides.max_gate_retries {
            self.max_gate_retries = value;
        }
        if let Some(value) = overrides.max_conflict_retries {
            self.max_conflict_retries = value;
        }
        if let Some(value) = overrides.max_architect_interventions {
            self.max_architect_interventions = value;
        }
        if let Some(value) = overrides.handoff_token_threshold {
            self.handoff_token_threshold = value;
        }
        if let Some(value) = overrides.handoff_round_threshold {
            self.handoff_round_threshold = value;
        }
        if let Some(value) = overrides.stall_timeout_minutes {
            self.stall_timeout_minutes = value;
        }
        if let Some(value) = overrides.architect_rotate_hint_rounds {
            self.architect_rotate_hint_rounds = value;
        }
    }

    fn assign(&mut self, field: &str, value: u64) -> Result<(), HubError> {
        let as_u32 = |field: &str| {
            u32::try_from(value).map_err(|_| {
                HubError::Validation(format!("{field} is out of range for u32: {value}"))
            })
        };
        match field {
            "max_concurrency" => self.max_concurrency = as_u32(field)?,
            "max_review_rounds" => self.max_review_rounds = as_u32(field)?,
            "max_gate_retries" => self.max_gate_retries = as_u32(field)?,
            "max_conflict_retries" => self.max_conflict_retries = as_u32(field)?,
            "max_architect_interventions" => self.max_architect_interventions = as_u32(field)?,
            "handoff_token_threshold" => self.handoff_token_threshold = value,
            "handoff_round_threshold" => self.handoff_round_threshold = as_u32(field)?,
            "stall_timeout_minutes" => self.stall_timeout_minutes = value,
            "architect_rotate_hint_rounds" => self.architect_rotate_hint_rounds = as_u32(field)?,
            _ => {
                return Err(HubError::Validation(format!(
                    "unknown config field: {field}"
                )));
            }
        }
        Ok(())
    }

    /// Thresholds are positive counters; zero would silently disable a gate.
    pub fn validate(&self) -> Result<(), HubError> {
        let checks = [
            ("max_concurrency", self.max_concurrency == 0),
            ("max_review_rounds", self.max_review_rounds == 0),
            ("max_gate_retries", self.max_gate_retries == 0),
            ("max_conflict_retries", self.max_conflict_retries == 0),
            (
                "max_architect_interventions",
                self.max_architect_interventions == 0,
            ),
            ("handoff_token_threshold", self.handoff_token_threshold == 0),
            ("handoff_round_threshold", self.handoff_round_threshold == 0),
            ("stall_timeout_minutes", self.stall_timeout_minutes == 0),
            (
                "architect_rotate_hint_rounds",
                self.architect_rotate_hint_rounds == 0,
            ),
        ];

        for (field, is_zero) in checks {
            if is_zero {
                return Err(HubError::Validation(format!(
                    "{field} must be greater than zero"
                )));
            }
        }
        Ok(())
    }
}

/// Runtime patch accepted by `PATCH /api/config`. Both thresholds are
/// optional; a present value must be a positive integer. Only the two
/// handoff thresholds are runtime-editable so the persisted `hub_control`
/// columns remain the single source of truth shared with the DSH settings UI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfigPatch {
    #[serde(default)]
    pub handoff_token_threshold: Option<u64>,
    #[serde(default)]
    pub handoff_round_threshold: Option<u32>,
}

impl RuntimeConfigPatch {
    /// Apply this patch onto `config` after validating the positive-integer
    /// constraint, without touching storage.
    pub fn apply(&self, config: &HubConfig) -> Result<HubConfig, HubError> {
        let mut next = config.clone();
        if let Some(value) = self.handoff_token_threshold {
            if value == 0 {
                return Err(HubError::Validation(
                    "handoff_token_threshold must be greater than zero".into(),
                ));
            }
            next.handoff_token_threshold = value;
        }
        if let Some(value) = self.handoff_round_threshold {
            if value == 0 {
                return Err(HubError::Validation(
                    "handoff_round_threshold must be greater than zero".into(),
                ));
            }
            next.handoff_round_threshold = value;
        }
        next.validate()?;
        Ok(next)
    }
}

fn ensure_known_field(field: &str) -> Result<(), HubError> {
    if FIELD_NAMES.contains(&field) {
        Ok(())
    } else {
        Err(HubError::Validation(format!(
            "unknown config field: {field}"
        )))
    }
}
