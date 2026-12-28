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
}

impl HarnessId {
    /// Stable display/iteration order used by every list API.
    pub const ALL: [HarnessId; 4] = [
        HarnessId::Antigravity,
        HarnessId::DshDesktop,
        HarnessId::ClaudeCode,
        HarnessId::CodexCli,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            HarnessId::Antigravity => "antigravity",
            HarnessId::DshDesktop => "dsh_desktop",
            HarnessId::ClaudeCode => "claude_code",
            HarnessId::CodexCli => "codex_cli",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            HarnessId::Antigravity => "Antigravity",
            HarnessId::DshDesktop => "DSH Desktop",
            HarnessId::ClaudeCode => "Claude Code",
            HarnessId::CodexCli => "Codex CLI",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "antigravity" => Some(HarnessId::Antigravity),
            "dsh_desktop" => Some(HarnessId::DshDesktop),
            "claude_code" => Some(HarnessId::ClaudeCode),
            "codex_cli" => Some(HarnessId::CodexCli),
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatPrefs {
    pub architect: HarnessId,
    pub tech_lead: HarnessId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_home: Option<PathBuf>,
}

impl Default for SeatPrefs {
    fn default() -> Self {
        Self {
            architect: HarnessId::Antigravity,
            tech_lead: HarnessId::DshDesktop,
            dsh_home: None,
        }
    }
}
