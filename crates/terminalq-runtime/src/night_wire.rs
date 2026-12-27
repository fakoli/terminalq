use serde::{Deserialize, Serialize};
use serde_json::Value;
use terminalq_finance::{RebriefComparisonSummary, ScenarioStarter};
use terminalq_store::messages::CollapsedThreadSummaryRecord;
use terminalq_store::search_pins::RoomPinRecord;

use crate::night_wire_mandate::{
    BookArtifact, LedgerArtifact, MandateArtifact, RebriefContribution, RebriefVerdictArtifact,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubmissionStatus {
    Filed,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilingStep {
    pub step_id: String,
    pub label: String,
    pub status: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilingProgress {
    pub submission_id: String,
    pub room_id: String,
    pub status: SubmissionStatus,
    pub steps: Vec<FilingStep>,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub scope_explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convened_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrincipalAttribution {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchSummary {
    pub contribution_id: String,
    pub author: PrincipalAttribution,
    pub title: String,
    pub summary: String,
    pub stance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotContribution {
    pub contribution_id: String,
    pub room_id: String,
    pub order: u64,
    pub author: PrincipalAttribution,
    pub kind: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub status: String,
    pub stance: Option<String>,
    pub revision: u64,
    pub created_at: String,
    pub evidence_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_contribution_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dissent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

impl From<RebriefContribution> for SnapshotContribution {
    fn from(value: RebriefContribution) -> Self {
        Self {
            contribution_id: value.contribution_id,
            room_id: value.room_id,
            order: value.order,
            author: value.author,
            kind: value.kind,
            title: value.title,
            summary: value.summary,
            body: value.body,
            status: value.status,
            stance: value.stance,
            revision: value.revision,
            created_at: value.created_at,
            evidence_ids: value.evidence_ids,
            linked_contribution_ids: value.linked_contribution_ids,
            latency_ms: value.latency_ms,
            latency_display: value.latency_display,
            dissent: value.dissent,
            query: value.query,
        }
    }
}

/// Exact response model for `components.schemas.SubmissionResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmissionResult {
    pub submission_id: String,
    pub room_id: String,
    pub status: SubmissionStatus,
    pub scope_explanation: Option<String>,
    pub revision: u64,
    pub filing: FilingProgress,
    pub dispatches: Vec<DispatchSummary>,
    pub artifact_ids: Vec<String>,
    pub lede: Option<String>,
    pub generated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceArtifact {
    pub evidence_id: String,
    pub room_id: String,
    pub source_name: String,
    pub source_kind: String,
    pub title: String,
    pub locator: String,
    pub excerpt: String,
    pub observation_time: String,
    pub retrieved_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableDissentItem {
    pub dissent_id: String,
    pub contributor: PrincipalAttribution,
    pub label: String,
    pub position: String,
    pub rationale: String,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefingArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub title: String,
    pub lede: String,
    pub version: u64,
    pub status: String,
    pub supersedes: Option<String>,
    pub contribution_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictArtifact {
    pub artifact_id: String,
    pub room_id: String,
    pub kind: String,
    pub revision: u64,
    pub created_at: String,
    pub verdict: String,
    pub verdict_code: String,
    pub confidence_label: String,
    pub dissent: Vec<DurableDissentItem>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foot_note: Option<String>,
}

impl From<RebriefVerdictArtifact> for VerdictArtifact {
    fn from(value: RebriefVerdictArtifact) -> Self {
        Self {
            artifact_id: value.artifact_id,
            room_id: value.room_id,
            kind: value.kind,
            revision: value.revision,
            created_at: value.created_at,
            verdict: value.verdict,
            verdict_code: value.verdict_code,
            confidence_label: value.confidence_label,
            dissent: value.dissent,
            status: value.status,
            stance_label: value.stance_label,
            move_summary: value.move_summary,
            window_label: value.window_label,
            foot_note: value.foot_note,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomDescriptor {
    pub room_id: String,
    pub title: String,
    pub profile: String,
    pub owner_principal_id: String,
    pub revision: u64,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotWatermark {
    pub event_seq: i64,
    pub captured_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotCounts {
    pub participants: usize,
    pub human_participants: usize,
    pub bot_participants: usize,
    pub contributions: usize,
    pub messages: usize,
    pub dispatches: usize,
    pub syntheses: usize,
    pub evidence_items: usize,
    pub dissent_items: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SnapshotArtifact {
    Briefing(BriefingArtifact),
    Mandate(MandateArtifact),
    Book(BookArtifact),
    Ledger(LedgerArtifact),
    Verdict(VerdictArtifact),
}

/// Contract-shaped authoritative room snapshot exposed by roomSnapshotGet.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RoomSnapshot {
    pub room: RoomDescriptor,
    pub mode: String,
    pub synthetic: bool,
    pub revision: u64,
    pub watermark: SnapshotWatermark,
    pub participants: Vec<Value>,
    pub contributions: Vec<Value>,
    pub artifacts: Vec<SnapshotArtifact>,
    pub evidence: Vec<EvidenceArtifact>,
    pub counts: SnapshotCounts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filing: Option<FilingProgress>,
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starters: Option<Vec<ScenarioStarter>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_summaries: Option<Vec<CollapsedThreadSummaryRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pins: Option<Vec<RoomPinRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebrief_comparisons: Option<Vec<RebriefComparisonSummary>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NightWireSnapshot {
    pub result: SubmissionResult,
    pub contributions: Vec<SnapshotContribution>,
    pub briefing: BriefingArtifact,
    pub verdict: VerdictArtifact,
    pub evidence: Vec<EvidenceArtifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DurableNightWireState {
    SubmissionProgress {
        room_revision: u64,
        filing: FilingProgress,
    },
    Submission {
        result: SubmissionResult,
    },
    Dispatch {
        dispatch: DispatchSummary,
        contribution: Box<SnapshotContribution>,
        evidence_ids: Vec<String>,
    },
    Briefing {
        briefing: BriefingArtifact,
        evidence: Vec<EvidenceArtifact>,
    },
    Verdict {
        verdict: VerdictArtifact,
    },
}
