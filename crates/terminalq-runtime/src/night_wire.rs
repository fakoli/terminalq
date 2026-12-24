use serde::{Deserialize, Serialize};

use crate::submission::NIGHT_WIRE_STARTER_PROMPT;
use crate::synthetic::{SyntheticError, SyntheticEvent, SyntheticRun};

const EVIDENCE_ID: &str = "evd_synthetic_filing_001";
const EVIDENCE_OBSERVATION_TIME: &str = "2026-01-15T14:20:00Z";
const BRIEFING_TITLE: &str = "Night Wire synthetic briefing";
const BRIEFING_LEDE: &str = "Synthetic evidence supports a measured watch posture while concentration remains within the demonstration mandate.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilingStep {
    pub step_id: String,
    pub label: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FilingProgress {
    pub submission_id: String,
    pub room_id: String,
    pub status: String,
    pub steps: Vec<FilingStep>,
    pub started_at: String,
    pub completed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrincipalAttribution {
    pub principal_id: String,
    pub kind: String,
    pub display_name: String,
    pub handle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dispatch {
    pub contribution_id: String,
    pub author: PrincipalAttribution,
    pub title: String,
    pub summary: String,
    pub stance: String,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DissentItem {
    pub dissent_id: String,
    pub contributor: PrincipalAttribution,
    pub label: String,
    pub position: String,
    pub rationale: String,
    pub linked_contribution_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BriefingArtifact {
    pub artifact_id: String,
    pub title: String,
    pub lede: String,
    pub created_at: String,
    pub contribution_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub dissent: Vec<DissentItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NightWireJourney {
    pub prompt: String,
    pub submission_id: String,
    pub room_id: String,
    pub revision: u64,
    pub filing: FilingProgress,
    pub dispatches: Vec<Dispatch>,
    pub briefing: BriefingArtifact,
    pub evidence: Vec<EvidenceArtifact>,
    pub generated_at: String,
    pub durable: SyntheticRun,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilingEvent {
    submission_id: String,
    step_id: String,
    label: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchEvent {
    contribution_id: String,
    order: u64,
    author: PrincipalAttributionDocument,
    contribution_kind: String,
    title: String,
    summary: String,
    status: String,
    stance: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalAttributionDocument {
    principal_id: String,
    kind: String,
    display_name: String,
    handle: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactEvent {
    artifact_id: String,
    artifact_kind: String,
    revision: u64,
    version: Option<u64>,
    status: String,
}

impl NightWireJourney {
    pub(crate) fn from_synthetic(run: SyntheticRun) -> Result<Self, SyntheticError> {
        let filing_event = unique_event(&run, "submission.filing")?;
        let dispatch_event = unique_event(&run, "contribution.created")?;
        let artifact_event = unique_event(&run, "artifact.published")?;
        let filing: FilingEvent = parse_payload(filing_event)?;
        let dispatch: DispatchEvent = parse_payload(dispatch_event)?;
        let artifact: ArtifactEvent = parse_payload(artifact_event)?;

        if filing.status != "complete"
            || dispatch.order == 0
            || dispatch.contribution_kind != "dispatch"
            || dispatch.status != "filed"
            || artifact.artifact_kind != "briefing"
            || artifact.revision == 0
            || artifact.version != Some(1)
            || artifact.status != "current"
        {
            return Err(SyntheticError::Script(
                "Night Wire script did not resolve to a filed briefing".to_string(),
            ));
        }
        let stance = dispatch.stance.ok_or_else(|| {
            SyntheticError::Script("Night Wire dispatch is missing its stance".to_string())
        })?;
        let evidence_ids = vec![EVIDENCE_ID.to_string()];
        let contribution_ids = vec![dispatch.contribution_id.clone()];
        let attributed_dispatch = Dispatch {
            contribution_id: dispatch.contribution_id,
            author: PrincipalAttribution {
                principal_id: dispatch.author.principal_id,
                kind: dispatch.author.kind,
                display_name: dispatch.author.display_name,
                handle: dispatch.author.handle,
            },
            title: dispatch.title,
            summary: dispatch.summary,
            stance,
            evidence_ids: evidence_ids.clone(),
        };
        let dissent = DissentItem {
            dissent_id: "dissent_synthetic_001".to_string(),
            contributor: PrincipalAttribution {
                principal_id: "prn_risk_bot".to_string(),
                kind: "bot".to_string(),
                display_name: "Risk Desk".to_string(),
                handle: Some("@risk".to_string()),
            },
            label: "challenge".to_string(),
            position: "Review the cap before increasing the synthetic position.".to_string(),
            rationale: "The demonstration position is within the cap but has limited headroom."
                .to_string(),
            linked_contribution_ids: contribution_ids.clone(),
            evidence_ids: evidence_ids.clone(),
        };
        let evidence = EvidenceArtifact {
            evidence_id: EVIDENCE_ID.to_string(),
            room_id: run.snapshot.room_id.clone(),
            source_name: "Synthetic filing index".to_string(),
            source_kind: "filing".to_string(),
            title: "Arcadia Systems demonstration filing".to_string(),
            locator: "synthetic://filings/arcadia/2026-q1".to_string(),
            excerpt: "Deterministic fixture excerpt showing stable synthetic revenue and margins."
                .to_string(),
            observation_time: EVIDENCE_OBSERVATION_TIME.to_string(),
            retrieved_at: filing_event.occurred_at.clone(),
        };
        let completed_at = run.snapshot.captured_at.clone();
        let room_id = run.snapshot.room_id.clone();
        let filing_progress = FilingProgress {
            submission_id: filing.submission_id.clone(),
            room_id: room_id.clone(),
            status: "filed".to_string(),
            steps: vec![
                FilingStep {
                    step_id: filing.step_id,
                    label: filing.label,
                    status: filing.status,
                    started_at: filing_event.occurred_at.clone(),
                    completed_at: Some(dispatch_event.occurred_at.clone()),
                },
                FilingStep {
                    step_id: "step_evidence_synthetic_001".to_string(),
                    label: "Linking synthetic evidence".to_string(),
                    status: "complete".to_string(),
                    started_at: dispatch_event.occurred_at.clone(),
                    completed_at: Some(artifact_event.occurred_at.clone()),
                },
                FilingStep {
                    step_id: "step_publish_synthetic_001".to_string(),
                    label: "Publishing briefing".to_string(),
                    status: "complete".to_string(),
                    started_at: artifact_event.occurred_at.clone(),
                    completed_at: Some(completed_at.clone()),
                },
            ],
            started_at: filing_event.occurred_at.clone(),
            completed_at: completed_at.clone(),
        };

        Ok(Self {
            prompt: NIGHT_WIRE_STARTER_PROMPT.to_string(),
            submission_id: filing.submission_id,
            room_id,
            revision: run.snapshot.revision,
            filing: filing_progress,
            dispatches: vec![attributed_dispatch],
            briefing: BriefingArtifact {
                artifact_id: artifact.artifact_id,
                title: BRIEFING_TITLE.to_string(),
                lede: BRIEFING_LEDE.to_string(),
                created_at: artifact_event.occurred_at.clone(),
                contribution_ids,
                evidence_ids,
                dissent: vec![dissent],
            },
            evidence: vec![evidence],
            generated_at: completed_at,
            durable: run,
        })
    }
}

fn unique_event<'a>(
    run: &'a SyntheticRun,
    event_type: &str,
) -> Result<&'a SyntheticEvent, SyntheticError> {
    let mut matches = run
        .events
        .iter()
        .filter(|event| event.event_type == event_type);
    let event = matches.next().ok_or_else(|| {
        SyntheticError::Script(format!("Night Wire script is missing {event_type:?}"))
    })?;
    if matches.next().is_some() {
        return Err(SyntheticError::Script(format!(
            "Night Wire script contains more than one {event_type:?} event"
        )));
    }
    Ok(event)
}

fn parse_payload<T: for<'de> Deserialize<'de>>(
    event: &SyntheticEvent,
) -> Result<T, SyntheticError> {
    serde_json::from_value(event.payload.clone()).map_err(|error| {
        SyntheticError::Script(format!(
            "Night Wire {:?} payload is invalid: {error}",
            event.event_type
        ))
    })
}
