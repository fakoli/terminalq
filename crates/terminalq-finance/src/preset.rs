//! Night Wire 5-agent room profile preset (`ATLAS`, `MARA`, `VIGIL`, `QUILL`, `LEDGER`).
//!
//! Specialists are instantiated per room as a room profile preset rather than
//! hardcoded as global platform invariants (PRD R007 / Astra Gap #1/#2).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::FinanceError;

/// Room profile identifier for the Night Wire finance desk preset.
pub const NIGHT_WIRE_PROFILE_ID: &str = "night_wire";

/// Maximum permitted character length for `Participant.activity` (OpenAPI `maxLength: 40`).
pub const MAX_ACTIVITY_CHARS: usize = 40;

/// Ordered five-specialist roster identifiers for a Night Wire room preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum NightWireAgent {
    Atlas,
    Mara,
    Vigil,
    Quill,
    Ledger,
}

impl NightWireAgent {
    /// Canonical roster display order in the Left Desk Rail.
    pub const ALL: [Self; 5] = [
        Self::Atlas,
        Self::Mara,
        Self::Vigil,
        Self::Quill,
        Self::Ledger,
    ];

    /// Stable synthetic bot principal identifier (`Identifier` schema pattern).
    pub const fn principal_id(self) -> &'static str {
        match self {
            Self::Atlas => "prn_atlas_bot",
            Self::Mara => "prn_mara_bot",
            Self::Vigil => "prn_vigil_bot",
            Self::Quill => "prn_quill_bot",
            Self::Ledger => "prn_ledger_bot",
        }
    }

    /// Uppercase desk callsign rendered in the Night Wire roster and dispatch slugs.
    pub const fn callsign(self) -> &'static str {
        match self {
            Self::Atlas => "ATLAS",
            Self::Mara => "MARA",
            Self::Vigil => "VIGIL",
            Self::Quill => "QUILL",
            Self::Ledger => "LEDGER",
        }
    }

    /// Title-cased display name for `Participant.display_name`.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Atlas => "Atlas",
            Self::Mara => "Mara",
            Self::Vigil => "Vigil",
            Self::Quill => "Quill",
            Self::Ledger => "Ledger",
        }
    }

    /// Single-letter mark rendered in the 28×28 roster square and 21×21 dispatch detent.
    pub const fn mark(self) -> &'static str {
        match self {
            Self::Atlas => "A",
            Self::Mara => "M",
            Self::Vigil => "V",
            Self::Quill => "Q",
            Self::Ledger => "L",
        }
    }

    /// Room `@handle` used for explicit addressing (`SubmissionRequest.addressed_principal_ids`).
    pub const fn handle(self) -> &'static str {
        match self {
            Self::Atlas => "@atlas",
            Self::Mara => "@macro",
            Self::Vigil => "@risk",
            Self::Quill => "@quill",
            Self::Ledger => "@ledger",
        }
    }

    /// Italic specialty label rendered beneath the callsign (`Participant.specialty`).
    pub const fn specialty(self) -> &'static str {
        match self {
            Self::Atlas => "desk chief",
            Self::Mara => "macro strategist",
            Self::Vigil => "risk officer",
            Self::Quill => "research analyst",
            Self::Ledger => "data steward",
        }
    }

    /// Default idle activity label (`<= 40` chars).
    pub const fn default_activity(self) -> &'static str {
        match self {
            Self::Atlas => "ready to synthesize",
            Self::Mara => "watching rates & FX",
            Self::Vigil => "watching caps & vol",
            Self::Quill => "watching SEC filings",
            Self::Ledger => "auditing provenance",
        }
    }

    /// Concise description of this specialist's remit used in honest scope explanations.
    pub const fn remit(self) -> &'static str {
        match self {
            Self::Atlas => {
                "synthesizes specialist dispatches into the sourced lede, verdict strip, and mandate rationale"
            }
            Self::Mara => {
                "reads Treasury yields, policy odds, duration, and dollar regime from macro series"
            }
            Self::Vigil => {
                "sizes single-name cap breaches, realized volatility, beta, and megacap cluster correlation, filing explicit dissent when warranted"
            }
            Self::Quill => {
                "inspects SEC filings, segment mix, security master attributes, and Street consensus"
            }
            Self::Ledger => {
                "verifies source freshness, flags cross-provider conflicts, and compiles the Provenance & Conflict Ledger"
            }
        }
    }

    /// Resolves a user `@mention` or callsign/role alias (`@risk`, `vigil`, `@macro`, `chief`, etc.).
    pub fn from_mention(token: &str) -> Option<Self> {
        let normalized = token.trim().trim_start_matches('@').to_ascii_lowercase();
        match normalized.as_str() {
            "atlas" | "chief" | "desk_chief" => Some(Self::Atlas),
            "mara" | "macro" => Some(Self::Mara),
            "vigil" | "risk" => Some(Self::Vigil),
            "quill" | "research" => Some(Self::Quill),
            "ledger" | "steward" => Some(Self::Ledger),
            _ => None,
        }
    }
}

impl FromStr for NightWireAgent {
    type Err = FinanceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "ATLAS" => Ok(Self::Atlas),
            "MARA" => Ok(Self::Mara),
            "VIGIL" => Ok(Self::Vigil),
            "QUILL" => Ok(Self::Quill),
            "LEDGER" => Ok(Self::Ledger),
            _ => Err(FinanceError::UnknownAgent(s.to_string())),
        }
    }
}

/// Live desk activity indicator orthogonal to frozen room membership status.
///
/// Matches `contracts/openapi.yaml` `Participant.activity_status` verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantActivityStatus {
    Ready,
    Reading,
    Dissent,
    Watching,
    AwaitingApproval,
    Paused,
    Unavailable,
}

/// Room-scoped specialist participant definition materialized from a room profile preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomPresetParticipant {
    pub room_id: String,
    pub profile_id: String,
    pub agent: NightWireAgent,
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    pub handle: String,
    pub role: String,
    pub specialty: String,
    pub status: String,
    pub joined_at: String,
    pub callsign: String,
    pub mark: String,
    pub activity: String,
    pub activity_status: ParticipantActivityStatus,
    pub remit: String,
}

impl RoomPresetParticipant {
    /// Updates live activity text and status while enforcing the 40-character contract limit.
    pub fn set_activity(
        &mut self,
        activity: impl Into<String>,
        activity_status: ParticipantActivityStatus,
    ) -> Result<(), FinanceError> {
        let activity = activity.into();
        validate_activity_len(self.agent, &activity)?;
        self.activity = activity;
        self.activity_status = activity_status;
        Ok(())
    }
}

/// Starter chip action behavior (`contracts/openapi.yaml` `StarterPrompt.action_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StarterActionMode {
    #[default]
    Submit,
    PopulateDraft,
}

impl StarterActionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::PopulateDraft => "populate_draft",
        }
    }
}

/// Authoritative room starter prompt chip (`contracts/openapi.yaml` `StarterPrompt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioStarter {
    pub starter_id: String,
    pub label: String,
    pub prompt: String,
    #[serde(default)]
    pub action_mode: StarterActionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addressing_hint: Option<String>,
}

/// Structured specialist remit entry used in honest scope explanations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecialistRemit {
    pub agent: NightWireAgent,
    pub principal_id: String,
    pub callsign: String,
    pub mark: String,
    pub handle: String,
    pub specialty: String,
    pub remit: String,
}

/// Materialized Night Wire room profile preset bound to a specific `room_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomProfilePreset {
    pub room_id: String,
    pub profile_id: String,
    pub title: String,
    pub participants: Vec<RoomPresetParticipant>,
    pub starters: Vec<ScenarioStarter>,
}

impl RoomProfilePreset {
    /// Looks up a room-profile participant by specialist identifier.
    pub fn participant(&self, agent: NightWireAgent) -> Option<&RoomPresetParticipant> {
        self.participants.iter().find(|p| p.agent == agent)
    }

    /// Looks up a mutable room-profile participant by specialist identifier.
    pub fn participant_mut(&mut self, agent: NightWireAgent) -> Option<&mut RoomPresetParticipant> {
        self.participants.iter_mut().find(|p| p.agent == agent)
    }
}

/// Validates that an activity string is non-empty and within the 40-char OpenAPI limit.
pub fn validate_activity_len(agent: NightWireAgent, activity: &str) -> Result<(), FinanceError> {
    let trimmed = activity.trim();
    if trimmed.is_empty() {
        return Err(FinanceError::EmptyField { field: "activity" });
    }
    let len = activity.chars().count();
    if len > MAX_ACTIVITY_CHARS {
        return Err(FinanceError::ActivityTooLong {
            agent: agent.callsign().to_string(),
            len,
            max: MAX_ACTIVITY_CHARS,
        });
    }
    Ok(())
}

/// Returns the canonical five Night Wire specialist remits.
pub fn night_wire_specialist_remits() -> Vec<SpecialistRemit> {
    NightWireAgent::ALL
        .into_iter()
        .map(|agent| SpecialistRemit {
            agent,
            principal_id: agent.principal_id().to_string(),
            callsign: agent.callsign().to_string(),
            mark: agent.mark().to_string(),
            handle: agent.handle().to_string(),
            specialty: agent.specialty().to_string(),
            remit: agent.remit().to_string(),
        })
        .collect()
}

/// Returns the three authoritative Night Wire synthetic starter prompts for personal rooms.
pub fn night_wire_starters() -> Vec<ScenarioStarter> {
    night_wire_starters_for_room(false)
}

/// Returns the three authoritative Night Wire starter prompts with room-appropriate `action_mode`:
/// personal rooms default to `submit`, while shared multi-human rooms default to `populate_draft`.
pub fn night_wire_starters_for_room(is_shared_human_room: bool) -> Vec<ScenarioStarter> {
    let action_mode = if is_shared_human_room {
        StarterActionMode::PopulateDraft
    } else {
        StarterActionMode::Submit
    };
    vec![
        ScenarioStarter {
            starter_id: "str_aapl_earnings".to_string(),
            label: "AAPL · earnings".to_string(),
            prompt: "How exposed am I to AAPL into the earnings print?".to_string(),
            action_mode,
            addressing_hint: None,
        },
        ScenarioStarter {
            starter_id: "str_portfolio_drift".to_string(),
            label: "Portfolio drift".to_string(),
            prompt: "Where has the book drifted from the mandate?".to_string(),
            action_mode,
            addressing_hint: None,
        },
        ScenarioStarter {
            starter_id: "str_nvda_print".to_string(),
            label: "NVDA · the print".to_string(),
            prompt: "How exposed am I to NVDA into the print?".to_string(),
            action_mode,
            addressing_hint: None,
        },
    ]
}

/// Instantiates the five-agent Night Wire room profile preset for a specific room.
///
/// The returned participants are explicitly bound to `room_id` and `profile_id = "night_wire"`
/// so Night Wire specialists remain a room profile preset rather than global platform invariants.
pub fn instantiate_night_wire_preset(
    room_id: impl Into<String>,
    joined_at: impl Into<String>,
) -> Result<RoomProfilePreset, FinanceError> {
    let room_id = room_id.into();
    if room_id.trim().is_empty() {
        return Err(FinanceError::EmptyField { field: "room_id" });
    }
    let joined_at = joined_at.into();
    if joined_at.trim().is_empty() {
        return Err(FinanceError::EmptyField { field: "joined_at" });
    }

    let mut participants = Vec::with_capacity(NightWireAgent::ALL.len());
    for agent in NightWireAgent::ALL {
        let activity = agent.default_activity().to_string();
        validate_activity_len(agent, &activity)?;
        participants.push(RoomPresetParticipant {
            room_id: room_id.clone(),
            profile_id: NIGHT_WIRE_PROFILE_ID.to_string(),
            agent,
            principal_id: agent.principal_id().to_string(),
            kind: "bot".to_string(),
            display_name: agent.display_name().to_string(),
            handle: agent.handle().to_string(),
            role: "bot".to_string(),
            specialty: agent.specialty().to_string(),
            status: "active".to_string(),
            joined_at: joined_at.clone(),
            callsign: agent.callsign().to_string(),
            mark: agent.mark().to_string(),
            activity,
            activity_status: ParticipantActivityStatus::Ready,
            remit: agent.remit().to_string(),
        });
    }

    Ok(RoomProfilePreset {
        room_id,
        profile_id: NIGHT_WIRE_PROFILE_ID.to_string(),
        title: "Night Wire".to_string(),
        participants,
        starters: night_wire_starters(),
    })
}
