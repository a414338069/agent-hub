//! Harness identifiers, seat roles and user preferences.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Execution harness that can host an Agent Hub seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessId {
    Antigravity,
    DshDesktop,
    ClaudeCode,
    CodexCli,
    PiAgent,
}

impl HarnessId {
    /// Stable display/iteration order used by every list API.
    pub const ALL: [HarnessId; 5] = [
        HarnessId::Antigravity,
        HarnessId::DshDesktop,
        HarnessId::ClaudeCode,
        HarnessId::CodexCli,
        HarnessId::PiAgent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            HarnessId::Antigravity => "antigravity",
            HarnessId::DshDesktop => "dsh_desktop",
            HarnessId::ClaudeCode => "claude_code",
            HarnessId::CodexCli => "codex_cli",
            HarnessId::PiAgent => "pi_agent",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            HarnessId::Antigravity => "Antigravity",
            HarnessId::DshDesktop => "DSH Desktop",
            HarnessId::ClaudeCode => "Claude Code",
            HarnessId::CodexCli => "Codex（Desktop / CLI）",
            HarnessId::PiAgent => "Pi Agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "antigravity" => Some(HarnessId::Antigravity),
            "dsh_desktop" => Some(HarnessId::DshDesktop),
            "claude_code" => Some(HarnessId::ClaudeCode),
            "codex_cli" => Some(HarnessId::CodexCli),
            "pi_agent" => Some(HarnessId::PiAgent),
            _ => None,
        }
    }
}

/// Seat a harness is being configured for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatRole {
    Architect,
    TechLead,
}

impl SeatRole {
    pub const ALL: [SeatRole; 2] = [SeatRole::Architect, SeatRole::TechLead];

    pub const fn as_str(self) -> &'static str {
        match self {
            SeatRole::Architect => "architect",
            SeatRole::TechLead => "tech_lead",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            SeatRole::Architect => "审阅席",
            SeatRole::TechLead => "交付席",
        }
    }

    pub const fn skill(self) -> &'static str {
        match self {
            SeatRole::Architect => "hub-architect",
            SeatRole::TechLead => "hub-tech-lead",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "architect" => Some(SeatRole::Architect),
            "tech_lead" => Some(SeatRole::TechLead),
            _ => None,
        }
    }
}

/// Runtime parameters for a managed CLI runner, grouped by harness in
/// `harness-prefs.json`. Every field is optional so older preferences files
/// keep parsing unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RunnerConfig {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thinking_effort: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub paused: bool,
}

impl RunnerConfig {
    /// Trim optional values (blank becomes unset) and reject control
    /// characters or overlong values.
    pub fn normalized(&self) -> Result<Self, String> {
        Ok(Self {
            model: normalize_runner_value("model", self.model.as_deref(), 128)?,
            thinking_effort: normalize_runner_value(
                "thinking_effort",
                self.thinking_effort.as_deref(),
                64,
            )?,
            permission_mode: normalize_runner_value(
                "permission_mode",
                self.permission_mode.as_deref(),
                64,
            )?,
            paused: self.paused,
        })
    }
}

fn normalize_runner_value(
    field: &str,
    value: Option<&str>,
    max_len: usize,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!(
            "runner_configs.{field} must not contain control characters"
        ));
    }
    if trimmed.chars().count() > max_len {
        return Err(format!(
            "runner_configs.{field} must be at most {max_len} characters"
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Persisted seat-to-harness assignment.
///
/// `tech_leads` is the ordered delivery-seat pool (at least one harness,
/// duplicates removed) and `tech_lead` mirrors its first entry so older
/// readers of `prefs.json` or `/api/harness/seats` keep working. The custom
/// serde implementation accepts both the legacy single `tech_lead` field and
/// the new `tech_leads` array, and always writes both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatPrefs {
    pub architect: HarnessId,
    /// Legacy single-seat mirror of `tech_leads[0]`.
    pub tech_lead: HarnessId,
    /// Ordered delivery-seat pool; never empty.
    pub tech_leads: Vec<HarnessId>,
    pub dsh_home: Option<PathBuf>,
    pub pi_agent_dir: Option<PathBuf>,
    /// Explicit Codex home override (`CODEX_HOME` and `<home>/.codex` are
    /// resolved by [`crate::harness::env::HarnessEnv`]).
    pub codex_home: Option<PathBuf>,
    /// Explicit Claude config directory override (`CLAUDE_CONFIG_DIR` and
    /// `<home>/.claude` are resolved by [`crate::harness::env::HarnessEnv`]).
    pub claude_config_dir: Option<PathBuf>,
    /// Per-harness managed-runner parameters.
    pub runner_configs: BTreeMap<HarnessId, RunnerConfig>,
}

impl Default for SeatPrefs {
    fn default() -> Self {
        Self {
            architect: HarnessId::Antigravity,
            tech_lead: HarnessId::DshDesktop,
            tech_leads: vec![HarnessId::DshDesktop],
            dsh_home: None,
            pi_agent_dir: None,
            codex_home: None,
            claude_config_dir: None,
            runner_configs: BTreeMap::new(),
        }
    }
}

impl SeatPrefs {
    /// Default delivery-seat harness used when neither `tech_leads` nor the
    /// legacy `tech_lead` field is present.
    pub const DEFAULT_TECH_LEAD: HarnessId = HarnessId::DshDesktop;

    /// Build preferences from a delivery-seat pool. Empty pools are rejected;
    /// duplicates are dropped keeping the first occurrence. `tech_lead`
    /// always mirrors the first entry.
    pub fn with_tech_leads(
        architect: HarnessId,
        tech_leads: Vec<HarnessId>,
        dsh_home: Option<PathBuf>,
        pi_agent_dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        let normalized = Self::normalize_tech_leads(tech_leads);
        let Some(first) = normalized.first().copied() else {
            return Err("tech_leads must contain at least one harness".to_owned());
        };
        Ok(Self {
            architect,
            tech_lead: first,
            tech_leads: normalized,
            dsh_home,
            pi_agent_dir,
            codex_home: None,
            claude_config_dir: None,
            runner_configs: BTreeMap::new(),
        })
    }

    /// Trim and validate every per-harness runner configuration, naming the
    /// offending harness in validation errors.
    pub fn normalize_runner_configs(
        configs: BTreeMap<HarnessId, RunnerConfig>,
    ) -> Result<BTreeMap<HarnessId, RunnerConfig>, String> {
        let mut normalized = BTreeMap::new();
        for (id, config) in configs {
            let config = config
                .normalized()
                .map_err(|error| format!("{}: {error}", id.as_str()))?;
            normalized.insert(id, config);
        }
        Ok(normalized)
    }

    /// Drop duplicate harness ids while preserving their first-seen order.
    pub fn normalize_tech_leads(tech_leads: impl IntoIterator<Item = HarnessId>) -> Vec<HarnessId> {
        let mut normalized: Vec<HarnessId> = Vec::new();
        for id in tech_leads {
            if !normalized.contains(&id) {
                normalized.push(id);
            }
        }
        normalized
    }

    /// Effective delivery-seat pool: `tech_leads` (deduped) falling back to
    /// the legacy single `tech_lead`. Never empty.
    pub fn effective_tech_leads(&self) -> Vec<HarnessId> {
        let mut leads = Self::normalize_tech_leads(self.tech_leads.iter().copied());
        if leads.is_empty() {
            leads.push(self.tech_lead);
        }
        leads
    }

    fn effective_tech_lead(&self) -> HarnessId {
        self.effective_tech_leads()
            .first()
            .copied()
            .unwrap_or(self.tech_lead)
    }
}

impl Serialize for SeatPrefs {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let tech_leads = self.effective_tech_leads();
        let tech_lead = self.effective_tech_lead();
        let field_count = 3
            + usize::from(self.dsh_home.is_some())
            + usize::from(self.pi_agent_dir.is_some())
            + usize::from(self.codex_home.is_some())
            + usize::from(self.claude_config_dir.is_some())
            + usize::from(!self.runner_configs.is_empty());
        let mut state = serializer.serialize_struct("SeatPrefs", field_count)?;
        state.serialize_field("architect", &self.architect)?;
        state.serialize_field("tech_lead", &tech_lead)?;
        state.serialize_field("tech_leads", &tech_leads)?;
        if let Some(dsh_home) = &self.dsh_home {
            state.serialize_field("dsh_home", dsh_home)?;
        }
        if let Some(pi_agent_dir) = &self.pi_agent_dir {
            state.serialize_field("pi_agent_dir", pi_agent_dir)?;
        }
        if let Some(codex_home) = &self.codex_home {
            state.serialize_field("codex_home", codex_home)?;
        }
        if let Some(claude_config_dir) = &self.claude_config_dir {
            state.serialize_field("claude_config_dir", claude_config_dir)?;
        }
        if !self.runner_configs.is_empty() {
            state.serialize_field("runner_configs", &self.runner_configs)?;
        }
        state.end()
    }
}

#[derive(Debug, Deserialize)]
struct SeatPrefsWire {
    #[serde(default)]
    architect: Option<HarnessId>,
    #[serde(default)]
    tech_lead: Option<HarnessId>,
    #[serde(default)]
    tech_leads: Option<Vec<HarnessId>>,
    #[serde(default)]
    dsh_home: Option<PathBuf>,
    #[serde(default)]
    pi_agent_dir: Option<PathBuf>,
    #[serde(default)]
    codex_home: Option<PathBuf>,
    #[serde(default)]
    claude_config_dir: Option<PathBuf>,
    #[serde(default)]
    runner_configs: Option<BTreeMap<HarnessId, RunnerConfig>>,
}

impl<'de> Deserialize<'de> for SeatPrefs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = SeatPrefsWire::deserialize(deserializer)?;
        let defaults = SeatPrefs::default();
        let architect = wire.architect.unwrap_or(defaults.architect);
        let tech_leads = match wire.tech_leads {
            Some(list) => {
                let normalized = SeatPrefs::normalize_tech_leads(list);
                if normalized.is_empty() {
                    return Err(serde::de::Error::custom(
                        "tech_leads must contain at least one harness",
                    ));
                }
                normalized
            }
            None => vec![wire.tech_lead.unwrap_or(SeatPrefs::DEFAULT_TECH_LEAD)],
        };
        let tech_lead = tech_leads
            .first()
            .copied()
            .expect("tech_leads is normalized to be non-empty");
        Ok(SeatPrefs {
            architect,
            tech_lead,
            tech_leads,
            dsh_home: wire.dsh_home,
            pi_agent_dir: wire.pi_agent_dir,
            codex_home: wire.codex_home,
            claude_config_dir: wire.claude_config_dir,
            runner_configs: wire.runner_configs.unwrap_or_default(),
        })
    }
}
