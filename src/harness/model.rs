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

    /// Whether this harness supports Agent Hub-managed MCP configuration for
    /// the reviewer seat. All five execution harnesses expose native MCP
    /// assembly in v0.7.0 (DSH Desktop via the managed `cordis.patch.yml`
    /// fence block and Pi Agent via `mcp.json`).
    pub const fn supports_mcp(self) -> bool {
        match self {
            HarnessId::Antigravity
            | HarnessId::DshDesktop
            | HarnessId::ClaudeCode
            | HarnessId::CodexCli
            | HarnessId::PiAgent => true,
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

/// One named workflow formation: exactly one reviewer seat plus one or more
/// delivery seats. The same harness may be reused across profiles and may even
/// serve both seats of one profile (for example a pure DSH or pure Pi loop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowProfile {
    /// Stable identifier referenced by the profiles API and snapshot onto
    /// initiatives. Empty ids from clients are generated during normalization.
    #[serde(default)]
    pub id: String,
    /// Display name shown in the assembly UI and snapshotted onto initiatives.
    #[serde(default)]
    pub name: String,
    /// Reviewer seat harness of this profile.
    #[serde(alias = "architect")]
    pub architect_harness: HarnessId,
    /// Ordered delivery-seat harnesses (at least one after normalization).
    #[serde(default)]
    pub delivery_harnesses: Vec<HarnessId>,
}

impl WorkflowProfile {
    /// Identifier synthesized for the default formation when a legacy
    /// `harness-prefs.json` carries no `profiles` array.
    pub const DEFAULT_ID: &'static str = "default";
    /// Display name of the synthesized default formation.
    pub const DEFAULT_NAME: &'static str = "默认编队";
}

/// Persisted seat-to-harness assignment.
///
/// `tech_leads` is the ordered delivery-seat pool (at least one harness,
/// duplicates removed) and `tech_lead` mirrors its first entry so older
/// readers of `prefs.json` or `/api/harness/seats` keep working. The custom
/// serde implementation accepts both the legacy single `tech_lead` field and
/// the new `tech_leads` array, and always writes both.
///
/// `profiles` holds the user-assembled workflow formations. When it is absent
/// from an older `harness-prefs.json`, one default formation is synthesized
/// from `architect` and the legacy delivery pool. Once profiles exist,
/// `effective_tech_leads()` returns the ordered deduplicated union of every
/// profile's `delivery_harnesses` so `RunnerSupervisor` keeps every referenced
/// CLI delivery seat online.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatPrefs {
    pub architect: HarnessId,
    /// Legacy single-seat mirror of `tech_leads[0]`.
    pub tech_lead: HarnessId,
    /// Ordered delivery-seat pool; never empty.
    pub tech_leads: Vec<HarnessId>,
    /// Workflow formations; always contains at least the default synthesized
    /// formation after construction or deserialization.
    pub profiles: Vec<WorkflowProfile>,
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
        let mut prefs = Self {
            architect: HarnessId::Antigravity,
            tech_lead: HarnessId::DshDesktop,
            tech_leads: vec![HarnessId::DshDesktop],
            profiles: Vec::new(),
            dsh_home: None,
            pi_agent_dir: None,
            codex_home: None,
            claude_config_dir: None,
            runner_configs: BTreeMap::new(),
        };
        prefs.profiles = vec![prefs.synthesized_default_profile()];
        prefs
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
        let profiles = vec![WorkflowProfile {
            id: WorkflowProfile::DEFAULT_ID.to_owned(),
            name: WorkflowProfile::DEFAULT_NAME.to_owned(),
            architect_harness: architect,
            delivery_harnesses: normalized.clone(),
        }];
        Ok(Self {
            architect,
            tech_lead: first,
            tech_leads: normalized,
            profiles,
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

    /// Validate and normalize a full workflow-profile list from the profiles
    /// API or a constructor. Empty lists are rejected, blank ids are generated
    /// from the name, duplicate ids are refused and delivery lists are deduped
    /// while preserving order.
    pub fn normalize_profiles(
        profiles: Vec<WorkflowProfile>,
    ) -> Result<Vec<WorkflowProfile>, String> {
        if profiles.is_empty() {
            return Err("profiles must contain at least one workflow profile".to_owned());
        }
        let mut normalized: Vec<WorkflowProfile> = Vec::with_capacity(profiles.len());
        for (index, profile) in profiles.into_iter().enumerate() {
            let name = profile.name.trim().to_owned();
            if name.is_empty() {
                return Err(format!("profiles[{index}].name must not be empty"));
            }
            if name.chars().any(char::is_control) {
                return Err(format!(
                    "profiles[{index}].name must not contain control characters"
                ));
            }
            if name.chars().count() > 128 {
                return Err(format!(
                    "profiles[{index}].name must be at most 128 characters"
                ));
            }
            let mut id = profile.id.trim().to_owned();
            if id.is_empty() {
                id = Self::generated_profile_id(&name, index, &normalized);
            }
            if id.chars().any(char::is_control) {
                return Err(format!(
                    "profiles[{index}].id must not contain control characters"
                ));
            }
            if id.chars().count() > 64 {
                return Err(format!(
                    "profiles[{index}].id must be at most 64 characters"
                ));
            }
            if normalized.iter().any(|existing| existing.id == id) {
                return Err(format!("duplicate profile id: {id}"));
            }
            let delivery_harnesses = Self::normalize_tech_leads(profile.delivery_harnesses);
            if delivery_harnesses.is_empty() {
                return Err(format!(
                    "profiles[{index}].delivery_harnesses must contain at least one harness"
                ));
            }
            normalized.push(WorkflowProfile {
                id,
                name,
                architect_harness: profile.architect_harness,
                delivery_harnesses,
            });
        }
        Ok(normalized)
    }

    fn generated_profile_id(name: &str, index: usize, existing: &[WorkflowProfile]) -> String {
        let mut base: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        while base.contains("--") {
            base = base.replace("--", "-");
        }
        let base = base.trim_matches('-').to_owned();
        let base = if base.is_empty() {
            format!("profile-{}", index + 1)
        } else {
            base
        };
        let mut candidate = base.clone();
        let mut suffix = 2u32;
        while existing.iter().any(|profile| profile.id == candidate) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        candidate
    }

    /// Replace the workflow formations, synchronizing the legacy `architect`,
    /// `tech_lead` and `tech_leads` mirrors from the normalized profiles.
    pub fn with_profiles(mut self, profiles: Vec<WorkflowProfile>) -> Result<Self, String> {
        let normalized = Self::normalize_profiles(profiles)?;
        let mut leads: Vec<HarnessId> = Vec::new();
        for profile in &normalized {
            for id in &profile.delivery_harnesses {
                if !leads.contains(id) {
                    leads.push(*id);
                }
            }
        }
        self.architect = normalized
            .first()
            .map(|profile| profile.architect_harness)
            .unwrap_or(self.architect);
        self.tech_lead = leads.first().copied().unwrap_or(self.tech_lead);
        self.tech_leads = leads;
        self.profiles = normalized;
        Ok(self)
    }

    /// Workflow formations as persisted, or one default formation synthesized
    /// from the legacy seat fields when `profiles` is empty.
    pub fn effective_profiles(&self) -> Vec<WorkflowProfile> {
        if !self.profiles.is_empty() {
            return self.profiles.clone();
        }
        vec![self.synthesized_default_profile()]
    }

    /// Whether `profiles` holds only the default formation synthesized from
    /// the legacy seat fields.
    pub fn profiles_are_legacy_default(&self) -> bool {
        self.profiles.len() == 1 && self.profiles[0] == self.synthesized_default_profile()
    }

    fn synthesized_default_profile(&self) -> WorkflowProfile {
        WorkflowProfile {
            id: WorkflowProfile::DEFAULT_ID.to_owned(),
            name: WorkflowProfile::DEFAULT_NAME.to_owned(),
            architect_harness: self.architect,
            delivery_harnesses: self.legacy_tech_leads(),
        }
    }

    fn legacy_tech_leads(&self) -> Vec<HarnessId> {
        let mut leads = Self::normalize_tech_leads(self.tech_leads.iter().copied());
        if leads.is_empty() {
            leads.push(self.tech_lead);
        }
        leads
    }

    /// Effective delivery-seat pool: when profiles exist, the ordered
    /// deduplicated union of every profile's `delivery_harnesses`; otherwise
    /// `tech_leads` (deduped) falling back to the legacy single `tech_lead`.
    /// Never empty.
    pub fn effective_tech_leads(&self) -> Vec<HarnessId> {
        if !self.profiles.is_empty() {
            let mut leads: Vec<HarnessId> = Vec::new();
            for profile in &self.profiles {
                for id in &profile.delivery_harnesses {
                    if !leads.contains(id) {
                        leads.push(*id);
                    }
                }
            }
            if !leads.is_empty() {
                return leads;
            }
        }
        self.legacy_tech_leads()
    }

    /// Effective reviewer seat: the first profile's reviewer, falling back to
    /// the legacy `architect` field.
    pub fn effective_architect(&self) -> HarnessId {
        self.effective_profiles()
            .first()
            .map(|profile| profile.architect_harness)
            .unwrap_or(self.architect)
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
        let profiles = self.effective_profiles();
        let field_count = 4
            + usize::from(self.dsh_home.is_some())
            + usize::from(self.pi_agent_dir.is_some())
            + usize::from(self.codex_home.is_some())
            + usize::from(self.claude_config_dir.is_some())
            + usize::from(!self.runner_configs.is_empty());
        let mut state = serializer.serialize_struct("SeatPrefs", field_count)?;
        state.serialize_field("architect", &self.effective_architect())?;
        state.serialize_field("tech_lead", &tech_lead)?;
        state.serialize_field("tech_leads", &tech_leads)?;
        state.serialize_field("profiles", &profiles)?;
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
    #[serde(default)]
    profiles: Option<Vec<WorkflowProfile>>,
}

impl<'de> Deserialize<'de> for SeatPrefs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = SeatPrefsWire::deserialize(deserializer)?;
        let defaults = SeatPrefs::default();
        let stored_profiles = match wire.profiles {
            Some(list) if !list.is_empty() => {
                SeatPrefs::normalize_profiles(list).map_err(serde::de::Error::custom)?
            }
            _ => Vec::new(),
        };
        let (profiles, architect, tech_leads) = if !stored_profiles.is_empty() {
            let architect = stored_profiles
                .first()
                .map(|profile| profile.architect_harness)
                .unwrap_or(defaults.architect);
            let mut leads: Vec<HarnessId> = Vec::new();
            for profile in &stored_profiles {
                for id in &profile.delivery_harnesses {
                    if !leads.contains(id) {
                        leads.push(*id);
                    }
                }
            }
            (stored_profiles, architect, leads)
        } else {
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
            let profiles = vec![WorkflowProfile {
                id: WorkflowProfile::DEFAULT_ID.to_owned(),
                name: WorkflowProfile::DEFAULT_NAME.to_owned(),
                architect_harness: architect,
                delivery_harnesses: tech_leads.clone(),
            }];
            (profiles, architect, tech_leads)
        };
        let tech_lead = tech_leads
            .first()
            .copied()
            .expect("tech_leads is normalized to be non-empty");
        Ok(SeatPrefs {
            architect,
            tech_lead,
            tech_leads,
            profiles,
            dsh_home: wire.dsh_home,
            pi_agent_dir: wire.pi_agent_dir,
            codex_home: wire.codex_home,
            claude_config_dir: wire.claude_config_dir,
            runner_configs: wire.runner_configs.unwrap_or_default(),
        })
    }
}
