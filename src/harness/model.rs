//! Harness identifiers, seat roles and user preferences.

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
            HarnessId::CodexCli => "Codex CLI",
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
}

impl Default for SeatPrefs {
    fn default() -> Self {
        Self {
            architect: HarnessId::Antigravity,
            tech_lead: HarnessId::DshDesktop,
            tech_leads: vec![HarnessId::DshDesktop],
            dsh_home: None,
            pi_agent_dir: None,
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
        })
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
        let field_count =
            3 + usize::from(self.dsh_home.is_some()) + usize::from(self.pi_agent_dir.is_some());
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
        })
    }
}
